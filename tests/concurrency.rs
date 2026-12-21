//! Work that runs at the same time: requests for different organizations, the opt-out next to
//! scoped work, spawned tasks, and joins racing for the same seat or link.

mod common;

use std::pin::pin;
use std::time::Duration;

use common::{Invoice, error, organization, refused, user};
use futures_util::{FutureExt, poll};
use laravel::crypt::{Cipher, Encrypter};
use laravel::db::Driver;
use laravel::event;
use laravel::model::{Draft, Hooks, create, model, update};
use laravel::rate_limit::Limit;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_organization::prelude::*;
use laravel_organization::{Error, MemberJoined, OrganizationServiceProvider, Plan, hooks};
use serde_json::json;

async fn pause() {
    laravel::task::sleep(Duration::from_millis(20)).await;
}

/// A receipt, whose own `creating` hook waits after the package's has checked it, so other work
/// runs, or the create is dropped, between that check and the insert.
#[belongs_to_organization]
#[model(hooks)]
pub struct Receipt {
    pub id: i64,
    pub organization_id: i64,
    pub number: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Hooks for Receipt {
    async fn creating(receipt: &mut Draft<Self>) -> laravel::Result<()> {
        hooks::creating(receipt)?;
        pause().await;
        Ok(())
    }
}

/// Acme, and Globex's receipt's key.
async fn acme_and_theirs() -> (Organization, i64) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let theirs = globex
        .execute(|| create!(Receipt { number: "G-1" }))
        .await
        .unwrap();
    (acme, theirs.id)
}

#[laravel::test(app = common::create)]
async fn a_create_dropped_after_its_hooks_leaves_their_check_to_no_query() {
    let (acme, id) = acme_and_theirs().await;

    acme.execute(|| async {
        let dropped = || {
            let create = create!(Receipt { number: "A-1" }).into_future();
            assert!(create.now_or_never().is_none(), "it waits in its hook");
        };
        dropped();
        refused(Receipt::find(id).await.map(drop));
        dropped();
        refused(
            update!(Receipt::query().filter(Receipt::id.eq(id)) { number: "G-x" })
                .await
                .map(drop),
        );
        dropped();
        refused(
            Receipt::query()
                .filter(Receipt::id.eq(id))
                .delete()
                .await
                .map(drop),
        );
        Ok(())
    })
    .await
    .unwrap();
}

/// Tasks that share a context, as `laravel::task::spawn`'s do, each have their own: one can't use
/// what another's hooks checked, nor use it up.
#[laravel::test(app = common::create)]
async fn one_tasks_checked_write_is_never_anothers() {
    let (acme, id) = acme_and_theirs().await;

    acme.execute(|| async {
        let mut create = pin!(create!(Receipt { number: "A-1" }).into_future());
        assert!(poll!(create.as_mut()).is_pending(), "it waits in its hook");
        let probes = laravel::task::spawn(async move {
            [
                Receipt::find(id).await.map(drop),
                update!(Receipt::query().filter(Receipt::id.eq(id)) { number: "G-x" })
                    .await
                    .map(drop),
                Receipt::query()
                    .filter(Receipt::id.eq(id))
                    .delete()
                    .await
                    .map(drop),
            ]
        })
        .await
        .unwrap();
        probes.into_iter().for_each(refused);
        assert_eq!(create.await?.organization_id, acme.id);
        Ok(())
    })
    .await
    .unwrap();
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
            Ok(tokio::join!(
                without_organization_scope(async {
                    pause().await;
                    Invoice::all().await
                }),
                async {
                    pause().await;
                    Invoice::all().await
                },
            ))
        })
        .await
        .unwrap();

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

/// `execute`'s organization is its work's alone: a task the work spawns with
/// `laravel::task::spawn` runs in the one outside, none here, so it fails closed until it
/// executes as the organization itself.
#[laravel::test(app = common::create)]
async fn a_task_spawned_inside_execute_executes_again() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();

    let (outside, inside) = acme
        .execute(|| async {
            let outside = laravel::task::spawn(async {
                let current = Organization::current().map(|organization| organization.id);
                (current, Invoice::scoped().pluck(Invoice::number).await)
            });
            let acme = acme.clone();
            let inside = laravel::task::spawn(async move {
                acme.execute(|| Invoice::scoped().pluck(Invoice::number))
                    .await
            });
            Ok((outside.await.unwrap(), inside.await.unwrap()))
        })
        .await
        .unwrap();
    assert_eq!(outside.0, None);
    assert_eq!(error(&outside.1.unwrap_err()), Error::NoCurrentOrganization);
    assert_eq!(inside.unwrap(), ["A-1"]);
    assert!(Organization::current().is_none());
}

/// `execute`s in tasks that share a context, as spawned ones do, each see their own.
#[laravel::test(app = common::create)]
async fn executes_in_spawned_tasks_each_keep_their_own_organization() {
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

    let tasks: Vec<_> = (0..8)
        .map(|index| {
            let organization = if index % 2 == 0 { &acme } else { &globex }.clone();
            laravel::task::spawn(async move {
                let numbers = organization
                    .execute(|| async {
                        pause().await;
                        Invoice::scoped().pluck(Invoice::number).await
                    })
                    .await
                    .unwrap();
                (organization.slug, numbers)
            })
        })
        .collect();
    for task in tasks {
        let (slug, numbers) = task.await.unwrap();
        let expected = if slug == "acme" { "A-1" } else { "G-1" };
        assert_eq!(numbers, [expected], "{slug}");
    }
    assert!(Organization::current().is_none());
}

fn two_seats() -> Application {
    common::configure_with(OrganizationServiceProvider::new().plans([Plan::new("team").seats(2)]))
        .create()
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

/// Joins at once wait their turn for the organization's lock, and every one gets it within the
/// wait, where checking for it every quarter second let 40 through.
#[laravel::test(app = common::create)]
async fn sixty_members_added_at_once_all_join() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let mut users = Vec::new();
    for n in 0..60 {
        users.push(user(&format!("Member{n}")).await);
    }

    let added = futures_util::future::join_all(
        users
            .iter()
            .map(|member| acme.add_member(member, Role::Member)),
    )
    .await;
    for result in &added {
        assert!(result.is_ok(), "{result:?}");
    }
    assert_eq!(acme.members().await.unwrap().len(), 61);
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

/// Two `execute`s at once in one task, as `join_all` over organizations runs them, each read
/// their own organization's rows, and leave none current after.
#[laravel::test(app = common::create)]
async fn two_executes_at_once_each_keep_their_own_organization() {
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

    let read = |organization: &Organization| {
        let organization = organization.clone();
        async move {
            organization
                .execute(|| async {
                    pause().await;
                    Invoice::scoped().pluck(Invoice::number).await
                })
                .await
                .unwrap()
        }
    };
    let (ours, theirs) = tokio::join!(read(&acme), read(&globex));
    assert_eq!(
        (ours, theirs),
        (vec!["A-1".to_owned()], vec!["G-1".to_owned()])
    );
    assert!(Organization::current().is_none());
}

/// Servers that each read Acme and its project once, as their requests did, then set keys of
/// their own at once: each set changes the settings as the database has them, under the row's
/// lock, so every key stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_setting_different_keys_at_once_keep_every_one() {
    const KEYS: usize = 8;
    let servers = common::servers(2).await;
    let (acme, website) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let acme = organization("Acme", &taylor).await;
            let website = create!(acme.projects() { name: "Website" }).await.unwrap();
            (acme, website)
        })
        .await;

    let sets: Vec<_> = (0..servers.apps.len())
        .flat_map(|server| (0..KEYS).map(move |key| (server, format!("server{server}.key{key}"))))
        .map(|(server, key)| {
            let app = servers.apps[server].clone();
            let (mut acme, mut website) = (acme.clone(), website.clone());
            tokio::spawn(async move {
                app.scope(async || {
                    acme.settings_mut().set(&key, true).await.unwrap();
                    website.settings_mut().set(&key, true).await.unwrap();
                })
                .await;
            })
        })
        .collect();
    for set in sets {
        set.await.unwrap();
    }

    let (acme, website) = servers
        .on(1, async || {
            let acme = Organization::find_or_fail(acme.id).await.unwrap();
            let website = acme
                .execute(|| Project::scoped().find_or_fail(website.id))
                .await
                .unwrap();
            (acme, website)
        })
        .await;
    for settings in [&acme.settings, &website.settings] {
        for server in 0..2 {
            let kept = settings[format!("server{server}")].as_object().unwrap();
            assert_eq!(kept.len(), KEYS, "{settings}");
        }
    }
}

/// A transfer whose heir another server removes between the transfer's read of the heir and its
/// writes fails, and the owner keeps the organization: the removed member never owns it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_racing_the_removal_of_its_heir_fails_and_keeps_the_owner() {
    let servers = common::servers(2).await;
    let (taylor, dana, acme) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let dana = user("Dana").await;
            let acme = organization("Acme", &taylor).await;
            acme.add_member(&dana, Role::Admin).await.unwrap();
            (taylor, dana, acme)
        })
        .await;

    // Server 0 read Dana's row and is about to open its transaction when server 1 removes Dana...
    let (reached, removal_may_start) = tokio::sync::oneshot::channel();
    let (removed, transfer_may_go_on) = std::sync::mpsc::channel::<()>();
    let removal = {
        let app = servers.apps[1].clone();
        let (acme, dana) = (acme.clone(), dana.clone());
        tokio::spawn(async move {
            removal_may_start.await.unwrap();
            app.scope(async || acme.remove_member(&dana).await)
                .await
                .unwrap();
            removed.send(()).unwrap();
        })
    };
    let transfer = servers
        .on(0, async || {
            let reached = std::sync::Mutex::new(Some(reached));
            let transfer_may_go_on = std::sync::Mutex::new(transfer_may_go_on);
            laravel::db::manager().before_starting_transaction(move |_, _| {
                if let Some(reached) = reached.lock().unwrap().take() {
                    reached.send(()).unwrap();
                    transfer_may_go_on.lock().unwrap().recv().unwrap();
                }
                Ok(())
            });
            acme.clone().transfer_ownership(&dana).await
        })
        .await;
    removal.await.unwrap();

    assert_eq!(error(&transfer.unwrap_err()), Error::NotAMember);
    servers
        .on(0, async || {
            let acme = Organization::find_or_fail(acme.id).await.unwrap();
            assert!(taylor.owns(&acme));
            assert_eq!(taylor.role_in(&acme).await.unwrap(), Some(Role::Owner));
            assert_eq!(dana.role_in(&acme).await.unwrap(), None);
        })
        .await;
}

/// Runs `late` on server 0, holding its first statement that `holds` matches, lowercased, until
/// `early` has run on server 1: so the other server's write lands between `late`'s check and its
/// own. A transaction's start is matched as `begin`: SQLite's, `BEGIN IMMEDIATE`, takes the
/// database's write lock, so a write held inside one keeps the other server from writing at all.
async fn between<T: Send + 'static, U>(
    servers: &common::Servers,
    holds: fn(&str) -> bool,
    early: impl Future<Output = T> + Send + 'static,
    late: impl AsyncFnOnce() -> U,
) -> (T, U) {
    let (reached, early_may_start) = tokio::sync::oneshot::channel();
    let (done, late_may_go_on) = std::sync::mpsc::channel::<()>();
    let app = servers.apps[1].clone();
    let early = tokio::spawn(async move {
        early_may_start.await.unwrap();
        let output = app.scope(async || early.await).await;
        done.send(()).unwrap();
        output
    });
    let late = servers
        .on(0, async || {
            let held = std::sync::Mutex::new(Some((reached, late_may_go_on)));
            let hold = std::sync::Arc::new(move |sql: &str| {
                if holds(sql)
                    && let Some((reached, go_on)) = held.lock().unwrap().take()
                {
                    reached.send(()).unwrap();
                    go_on.recv().unwrap();
                }
            });
            let at_begin = hold.clone();
            laravel::db::manager().before_starting_transaction(move |_, level| {
                if level == 0 {
                    at_begin("begin");
                }
                Ok(())
            });
            laravel::db::manager().before_executing(move |query| {
                hold(&query.sql.to_lowercase());
                Ok(())
            });
            late().await
        })
        .await;
    (early.await.unwrap(), late)
}

/// Two servers creating an organization of the same name at once may both pick its slug: the
/// database refuses the later insert, as the README says, and trying again takes the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_creating_organizations_of_one_name_at_once_get_slugs_apart_on_a_retry() {
    let servers = common::servers(2).await;
    let taylor = servers.on(0, async || user("Taylor").await).await;
    let theirs = {
        let taylor = taylor.clone();
        async move { organization("Acme", &taylor).await }
    };
    let (theirs, ours) = between(
        &servers,
        |sql| sql.starts_with("insert into") && sql.contains("organizations"),
        theirs,
        async || {
            let lost = create!(Organization {
                name: "Acme",
                owner_id: taylor.id
            })
            .await;
            let again = create!(Organization {
                name: "Acme",
                owner_id: taylor.id
            })
            .await;
            (lost, again)
        },
    )
    .await;

    assert_eq!(theirs.slug, "acme");
    let (lost, again) = ours;
    assert!(laravel::db::is_unique_violation(&lost.unwrap_err()));
    assert_eq!(again.unwrap().slug, "acme-2");
}

/// Two servers giving a member a role in a project at once, where they had none of their own,
/// both succeed, and the member keeps one row there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_giving_a_project_role_at_once_both_succeed() {
    let servers = common::servers(2).await;
    let (dana, website) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let dana = user("Dana").await;
            let acme = organization("Acme", &taylor).await;
            acme.add_member(&dana, Role::Member).await.unwrap();
            let website = create!(acme.projects() { name: "Website" }).await.unwrap();
            (dana, website)
        })
        .await;
    let theirs = {
        let (dana, website) = (dana.clone(), website.clone());
        async move { website.update_role(&dana, Role::Member).await }
    };
    let (theirs, ours) = between(
        &servers,
        |sql| sql.starts_with("insert into") && sql.contains("memberships"),
        theirs,
        async || website.update_role(&dana, Role::Admin).await,
    )
    .await;

    theirs.unwrap();
    assert_eq!(ours.unwrap().role, Role::Admin);
    servers
        .on(1, async || {
            assert_eq!(dana.role_in(&website).await.unwrap(), Some(Role::Admin));
        })
        .await;
}

/// Two servers adding the same domain at once both get it, as adding one the organization has
/// does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_adding_the_same_domain_at_once_both_get_it() {
    let servers = common::servers(2).await;
    let acme = servers
        .on(0, async || {
            organization("Acme", &user("Taylor").await).await
        })
        .await;
    let theirs = {
        let acme = acme.clone();
        async move { acme.domains().add("app.acme.com").await }
    };
    // Held before its insert's transaction, after its check...
    let (theirs, ours) = between(
        &servers,
        |sql| sql == "begin",
        theirs,
        async || acme.domains().add("app.acme.com").await,
    )
    .await;

    assert_eq!(ours.unwrap().id, theirs.unwrap().id);
}

/// Two servers whose cache store is the shared database, for the code lookups' counts and the
/// joins' lock.
async fn servers_sharing_their_cache() -> common::Servers {
    common::servers_on(
        2,
        || {
            OrganizationServiceProvider::new()
                .invitation_code_limits(Limit::per_hour(5), Limit::per_hour(1000))
        },
        &[("CACHE_STORE", "database")],
    )
    .await
}

/// Lookups of codes on two servers at once count as one: of twenty by one user, the five the limit
/// allows get through, the others are a `429`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_looking_up_codes_at_once_keep_to_the_limit() {
    let servers = servers_sharing_their_cache().await;
    let dana = servers.on(0, async || user("Dana").await).await;

    let lookups: Vec<_> = (0..20)
        .map(|i| {
            let (app, dana) = (servers.apps[i % 2].clone(), dana.clone());
            tokio::spawn(async move {
                app.get("/codes/ABCD-1234")
                    .acting_as(&dana)
                    .await
                    .status()
                    .as_u16()
            })
        })
        .collect();
    let mut statuses = Vec::new();
    for lookup in lookups {
        statuses.push(lookup.await.unwrap());
    }

    statuses.sort_unstable();
    assert_eq!(statuses, [[404; 5].as_slice(), &[429; 15]].concat());
}

/// Two people accepting one code at once on two servers: the first joins, and the code is used up
/// for the second, who finds it closed under the lock, or no longer finds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_accepting_one_code_at_once_join_once() {
    let servers = servers_sharing_their_cache().await;
    let (acme, code, people) = servers
        .on(0, async || {
            let acme = organization("Acme", &user("Taylor").await).await;
            let code = acme.invite_code().create().await.unwrap();
            (
                acme,
                code.plain_text_token,
                [user("Dana").await, user("Erin").await],
            )
        })
        .await;

    let accepts: Vec<_> = people
        .into_iter()
        .enumerate()
        .map(|(i, person)| {
            let (app, code) = (servers.apps[i].clone(), code.clone());
            tokio::spawn(async move {
                let accepted = app
                    .post(format!("/codes/{code}/accept"))
                    .acting_as(&person)
                    .await;
                accepted.status().as_u16()
            })
        })
        .collect();
    let mut statuses = Vec::new();
    for accept in accepts {
        statuses.push(accept.await.unwrap());
    }

    statuses.sort_unstable();
    assert!(
        statuses == [200, 404] || statuses == [200, 410],
        "{statuses:?}"
    );
    let members = servers.on(1, async || acme.members().await.unwrap()).await;
    assert_eq!(members.len(), 2, "the owner and one of them");
}

/// Two servers without a shared cache store, so each takes the join lock on its own, accepting one
/// code at once still let one person in: one server's accept reads the code open, then waits while
/// the other's joins, and the database, which has it used, refuses the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_without_a_shared_lock_accept_one_code_once() {
    let servers = common::servers(2).await;
    let (acme, code, dana, erin) = servers
        .on(0, async || {
            let acme = organization("Acme", &user("Taylor").await).await;
            let code = acme.invite_code().create().await.unwrap().invitation;
            (acme, code, user("Dana").await, user("Erin").await)
        })
        .await;

    let theirs = {
        let code = code.clone();
        async move { code.accept(&erin).await }
    };
    // Server 0's accept holds at its transaction's start, once it has read the code open...
    let (theirs, ours) = between(
        &servers,
        |sql| sql == "begin",
        theirs,
        async || code.accept(&dana).await,
    )
    .await;

    assert!(theirs.is_ok(), "{theirs:?}");
    assert_eq!(
        error(&ours.unwrap_err()),
        Error::InvitationClosed("accepted")
    );
    let members = servers.on(1, async || acme.members().await.unwrap()).await;
    assert_eq!(members.len(), 2, "the owner and Erin");
}

/// Before `laravel migrate` has made `organization_keys`, as a new version serving before it ran,
/// a create outside a transaction fails without leaving the organization, keyless, for a retry to
/// give the next slug.
#[tokio::test(flavor = "multi_thread")]
async fn an_organization_isnt_left_without_its_key() {
    let servers = common::servers(1).await;
    servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            laravel::db::default_connection()
                .unwrap()
                .schema()
                .drop("organization_keys")
                .await
                .unwrap();

            let failed = create!(Organization {
                name: "Acme",
                owner_id: taylor.id
            })
            .await;

            assert!(failed.is_err());
            assert_eq!(Organization::query().count().await.unwrap(), 0);
        })
        .await;
}

/// Two servers asking for a new organization's key at once, one storing its key between the
/// other's read and its insert, get the same key: the stored one. Again with the later server in a
/// transaction that read first, as a request with row-level security runs in, whose snapshot on
/// MySQL wouldn't see the other's key but for the lock; not on SQLite, whose transaction holds
/// the database's write lock from its start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_asking_for_an_organizations_key_at_once_get_the_same_one() {
    // Servers share their key, which a test app makes its own of otherwise...
    let key = Encrypter::generate_key(Cipher::Aes256Cbc);
    let servers = common::servers_on(
        2,
        OrganizationServiceProvider::new,
        &[("APP_KEY", key.as_str())],
    )
    .await;
    let (acme, globex, sqlite) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let sqlite = laravel::db::default_connection().unwrap().driver() == Driver::Sqlite;
            (
                organization("Acme", &taylor).await,
                organization("Globex", &taylor).await,
                sqlite,
            )
        })
        .await;
    // As organizations from before keys were made with them, which get theirs on first use...
    servers
        .on(0, async || {
            laravel::db::table("organization_keys")
                .delete()
                .await
                .unwrap();
        })
        .await;
    let inserts_a_key = |sql: &str| sql.starts_with("insert") && sql.contains("organization_keys");

    for (organization, in_a_transaction) in [(acme, false), (globex, !sqlite)] {
        let theirs = {
            let organization = organization.clone();
            async move { organization.encrypter().await.unwrap() }
        };
        let (theirs, ours) = between(&servers, inserts_a_key, theirs, async || {
            if in_a_transaction {
                laravel::db::transaction(async |_| {
                    Organization::find_or_fail(organization.id).await?;
                    organization.encrypter().await
                })
                .await
            } else {
                organization.encrypter().await
            }
        })
        .await;

        let ours = ours.unwrap();
        let letter = ours.encrypt_string("Dear parents").unwrap();
        assert_eq!(theirs.decrypt_string(&letter).unwrap(), "Dear parents");
    }
}
