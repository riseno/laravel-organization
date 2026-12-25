//! A database for each organization: made, migrated and seeded with the organization, its
//! requests and `execute` on it, the package's own tables and the framework's stores still
//! central, its pool, `organization:migrate` on several servers at once, workers' connections, and
//! dropped with the purge.

mod common;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use common::{
    Note, User, isolation, organization, per_organization, per_organization_servers, user,
};
use laravel::config::{cache, queue};
use laravel::db::{self, seeder};
use laravel::feature::{HasFeatures, flag};
use laravel::model::{create, update, without_events};
use laravel::queue::{Queueable, job};
use laravel::storage;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::prelude::*;
use laravel_organization::{DatabasePerOrganization, OrganizationServiceProvider, Plan};

/// Inertia resolves a lazy prop once the route's middleware is done, off the organization's
/// database though `Organization::current()` still names it, so a lazy prop that reads the
/// organization's tables runs in `organization.execute(..)`, as the README says.
#[cfg(feature = "inertia")]
#[laravel::test(app = per_organization)]
async fn a_lazy_inertia_prop_reads_the_organizations_database_inside_execute(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Note { body: "Hello" }))
        .await
        .unwrap();
    let page = |path| {
        app.get(path)
            .header("x-organization", "acme")
            .header("x-inertia", "true")
            .acting_as(&taylor)
    };

    page("/notes/page")
        .await
        .assert_inertia()
        .equals("notes", json!(["Hello"]));
    page("/notes/page/outside-execute")
        .await
        .assert_status(500)
        .assert_see("this query runs on another one: the central database");
}

/// The framework's database stores, which name no connection, so the provider points them at the
/// central one.
fn with_database_stores() -> Application {
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation()))
        .with_envs(DATABASE_STORES.iter().copied())
        .create()
}

const DATABASE_STORES: &[(&str, &str)] = &[
    ("CACHE_STORE", "database"),
    ("QUEUE_CONNECTION", "database"),
    ("FEATURE_STORE", "database"),
];

/// Writes a note in whatever organization is current when it runs.
#[derive(Queueable)]
pub struct WriteNote {
    pub body: String,
}

#[job]
impl WriteNote {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Note { body: self.body }).await.map(drop)
    }
}

static DISPATCHED_IN: Mutex<Vec<Option<i64>>> = Mutex::new(Vec::new());

/// Fails, then writes its note in its `failed` hook, in the organization it was dispatched in.
#[derive(Queueable)]
pub struct WriteNoteWhenFailed {
    pub body: String,
}

#[job]
impl WriteNoteWhenFailed {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        Err(laravel::Error::msg("the note can't be written yet"))
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        DISPATCHED_IN
            .lock()
            .unwrap()
            .push(Organization::dispatched_in());
        InOrganization::run(|| create!(Note { body: self.body }))
            .await
            .map(drop)
    }
}

#[flag]
pub fn exports(_organization: &Organization) -> bool {
    false
}

/// With a plan, whose limits count the central tables from inside an organization.
fn per_organization_on_a_plan() -> Application {
    let provider = OrganizationServiceProvider::new()
        .isolation(isolation())
        .plans([Plan::new("team").seats(2).max("projects", 1)]);
    common::per_organization_with(provider).create()
}

#[laravel::test(app = per_organization)]
async fn each_organization_keeps_its_rows_in_its_own_database() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    acme.execute(|| create!(Note { body: "Acme's" }))
        .await
        .unwrap();
    globex
        .execute(|| create!(Note { body: "Globex's" }))
        .await
        .unwrap();

    // With the guard off, every row of each database is its organization's...
    let ours = acme
        .execute(|| Note::query().pluck(Note::body))
        .await
        .unwrap();
    assert_eq!(ours, ["Acme's"]);
    let theirs = globex.execute(|| Note::all()).await.unwrap();
    assert_eq!(theirs.len(), 1);
    // And the central database has none...
    assert!(Note::all().await.is_err());
}

#[laravel::test(app = per_organization)]
async fn a_request_runs_on_its_organizations_database(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    organization("Globex", &taylor).await;
    acme.execute(|| create!(Note { body: "Hello" }))
        .await
        .unwrap();
    let website = acme
        .execute(|| create!(acme.projects() { name: "Website" }))
        .await
        .unwrap();

    app.get("/notes")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(json!(["Hello"]));
    app.get("/notes")
        .header("x-organization", "globex")
        .acting_as(&taylor)
        .await
        .assert_json(json!([]));
    // The project is in Acme's database too...
    app.get(format!("/acme/projects/{}", website.slug))
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json_path("project", "website");
}

#[laravel::test(app = with_database_stores)]
async fn the_frameworks_stores_stay_central_inside_an_organization(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    // Acme's database has none of their tables, so each of these fails unless it's central...
    acme.execute(|| async {
        laravel::cache::put("greeting", "hello", 1.minutes()).await?;
        assert!(
            laravel::cache::lock("report", 1.minutes())?
                .acquire()
                .await?
        );
        acme.features().activate(exports).await?;
        WriteNote {
            body: "Later".into(),
        }
        .dispatch()
        .await
    })
    .await
    .unwrap();

    assert_eq!(
        laravel::cache::get::<String>("greeting").await.unwrap(),
        Some("hello".into())
    );
    assert!(
        laravel::cache::lock("report", 1.minutes())
            .unwrap()
            .is_locked()
            .await
            .unwrap()
    );
    assert_eq!(db::table("features").count().await.unwrap(), 1);
    assert_eq!(db::table("jobs").count().await.unwrap(), 1);
    app.command("queue:work --stop-when-empty")
        .await
        .assert_successful();
    let notes = acme.execute(|| Note::query().pluck(Note::body)).await;
    assert_eq!(notes.unwrap(), ["Later"]);
}

/// A job runs on its organization's database though `execute` made it current where it runs, as
/// a test's `app.job` and a `sync` job run inside `execute`'s work.
#[laravel::test(app = with_database_stores)]
async fn a_job_runs_on_its_organizations_database_inside_execute(app: Application) {
    let acme = organization("Acme", &user("Taylor").await).await;

    acme.execute(|| async {
        let job = WriteNote {
            body: "By app.job".into(),
        };
        app.job(job).await.assert_succeeded();
        WriteNote {
            body: "On the sync queue".into(),
        }
        .dispatch_sync()
        .await
    })
    .await
    .unwrap();

    assert_eq!(notes(&acme).await, ["By app.job", "On the sync queue"]);
}

/// A job's `failed` hook, which the queue runs outside the job's middleware, reads the
/// organization the job was dispatched in, and `InOrganization::run` runs its work there, on its
/// database: a trashed organization's too, whose job failed for that.
#[laravel::test(app = with_database_stores)]
async fn a_failed_hook_runs_in_the_organization_the_job_was_dispatched_in(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let mut globex = organization("Globex", &taylor).await;
    for (organization, body) in [(&acme, "Acme's"), (&globex, "Globex's")] {
        let job = WriteNoteWhenFailed { body: body.into() };
        organization.execute(|| job.dispatch()).await.unwrap();
    }
    globex.trash().await.unwrap();

    app.command("queue:work --stop-when-empty")
        .await
        .assert_successful();

    assert_eq!(notes(&acme).await, ["Acme's"]);
    assert_eq!(notes(&globex).await, ["Globex's"]);
    assert_eq!(
        DISPATCHED_IN.lock().unwrap().as_slice(),
        [Some(acme.id), Some(globex.id)]
    );
    assert_eq!(db::table("failed_jobs").count().await.unwrap(), 2);
}

/// A connection the environment or the app's own configuration names for a store stays; the
/// rest are pinned.
#[laravel::test(app = with_stores_named)]
async fn a_stores_connection_the_app_names_stays() {
    let config = laravel::config();
    let central = Some(config.database.default.as_str());
    let queue::ConnectionConfig::Database(jobs) = &config.queue.connections["database"] else {
        unreachable!()
    };
    assert_eq!(jobs.connection.as_deref(), Some("jobs"));
    let queue::FailedJobs::Database(failed) = &config.queue.failed else {
        unreachable!()
    };
    assert_eq!(failed.connection.as_deref(), Some("audit"));
    let cache::StoreConfig::Database(cache) = &config.cache.stores["database"] else {
        unreachable!()
    };
    assert_eq!(cache.connection.as_deref(), central);
    assert_eq!(config.features.connection.as_deref(), central);
}

fn with_stores_named() -> Application {
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation()))
        .with_env("DB_QUEUE_CONNECTION", "jobs")
        .with_config(|config, _| {
            config.queue.failed = queue::DatabaseFailedJobs::new().connection("audit").into();
        })
        .create()
}

#[laravel::test(app = with_a_pool)]
async fn an_organizations_pool_is_its_own() {
    let acme = organization("Acme", &user("Taylor").await).await;

    let pool = db::manager()
        .configuration(&format!("organization_{}", acme.id))
        .unwrap();
    // The pool's own size, from the small default's 60-second idle timeout, not the central's...
    assert_eq!(pool.max_connections, 5);
    assert_eq!(pool.idle_timeout, Some(60.seconds().into()));
}

fn with_a_pool() -> Application {
    let isolation = isolation().pool(|pool| pool.max_connections(5));
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation))
        .with_env("DB_MAX_CONNECTIONS", "20")
        .create()
}

/// A server that requires row-level security doesn't start where its policies can't hold, as on
/// the tests' superuser, and says how a command that runs as the database's owner starts:
/// `ORGANIZATION_REQUIRE_RLS=false`, with which `migrate` runs, though scoped tables have no
/// policy yet. A role the policies apply to starts, once every scoped table has one. On MySQL and
/// SQLite it changes nothing, as there's nothing to check, and requiring it of a provider without
/// row-level security stops the boot on every database.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_requires_row_level_security_doesnt_start_where_it_cant_hold() {
    let required = || OrganizationServiceProvider::new().require_row_level_security();
    let boot = async |app: laravel::foundation::ApplicationBuilder| {
        app.create().boot().await.map_err(|error| error.to_string())
    };

    let without = common::configure().with_env("ORGANIZATION_REQUIRE_RLS", "true");
    let refused = boot(without).await.unwrap_err();
    assert!(refused.contains("add `.row_level_security()`"), "{refused}");
    if !common::database_url().starts_with("postgres") {
        boot(common::configure_with(required())).await.unwrap();
        return;
    }

    // The tests' role is a superuser, as a hosting provider's owner role often is...
    let refused = boot(common::configure_with(required())).await.unwrap_err();
    assert!(
        refused.contains("Row-level security doesn't apply to the database role `postgres`"),
        "{refused}"
    );
    assert!(
        refused.contains("starts with `ORGANIZATION_REQUIRE_RLS=false`"),
        "{refused}"
    );
    // ...which the variable requires of `row_level_security()` alone too, and lets `migrate` run as...
    let in_production = OrganizationServiceProvider::new().row_level_security();
    let in_production =
        common::configure_with(in_production).with_env("ORGANIZATION_REQUIRE_RLS", "true");
    assert!(boot(in_production).await.is_err());
    let migrated = common::servers_on(1, required, &[("ORGANIZATION_REQUIRE_RLS", "false")]).await;
    migrated.apps[0]
        .command("migrate --force")
        .await
        .assert_successful();

    // ...and a role it applies to starts, unless its reads go to a reader that's a superuser.
    migrated
        .on(0, async || {
            db::query!(
                "do $$ begin create role laravel_organization_app login password 'password'; exception when duplicate_object then null; end $$"
            )
            .statement()
            .await
            .unwrap();
        })
        .await;
    let mut as_the_app = url::Url::parse(&common::database_url()).unwrap();
    as_the_app.set_username("laravel_organization_app").unwrap();
    as_the_app.set_password(Some("password")).unwrap();
    boot(common::on_database(required(), as_the_app.as_str()))
        .await
        .unwrap();
    let reader = common::database_url();
    let read_as_postgres =
        common::on_database(required(), as_the_app.as_str()).with_env("DB_READ_HOSTS", &reader);
    let refused = boot(read_as_postgres).await.unwrap_err();
    assert!(
        refused.contains("the database role `postgres`"),
        "{refused}"
    );

    // Nor where a scoped table has no policy, as the migrations give only `invoices` and `tasks`
    // one: it names each table, and starts once every one has it...
    let mut on_migrated = url::Url::parse(&migrated.database.url).unwrap();
    on_migrated
        .set_username("laravel_organization_app")
        .unwrap();
    on_migrated.set_password(Some("password")).unwrap();
    let as_the_app = || common::on_database(required(), on_migrated.as_str());
    let refused = boot(as_the_app()).await.unwrap_err();
    assert!(
        refused.contains(
            "No row-level security policy protects `environments`, `invoice_lines`, so only"
        ),
        "{refused}"
    );
    migrated
        .on(0, async || {
            db::transaction(async |tx| {
                laravel_organization::rls::enable(tx, "environments").await?;
                laravel_organization::rls::enable(tx, "invoice_lines").await
            })
            .await
            .unwrap();
        })
        .await;
    boot(as_the_app()).await.unwrap();

    // ...nor where a table keeps its policy but it doesn't apply: row-level security turned off
    // for the table, or not forced on a table the role owns, which the owner bypasses.
    let alter = async |statements: &[&'static str]| {
        migrated
            .on(0, async || {
                for statement in statements {
                    let connection = db::default_connection().unwrap();
                    connection.query(*statement).statement().await.unwrap();
                }
            })
            .await;
    };
    alter(&["alter table invoices disable row level security"]).await;
    let refused = boot(as_the_app()).await.unwrap_err();
    assert!(
        refused.contains("The policies of `invoices` don't apply"),
        "{refused}"
    );
    alter(&[
        "alter table invoices enable row level security",
        "alter table invoices no force row level security",
    ])
    .await;
    boot(as_the_app()).await.unwrap();
    alter(&["alter table invoices owner to laravel_organization_app"]).await;
    let refused = boot(as_the_app()).await.unwrap_err();
    assert!(
        refused.contains("The policies of `invoices` don't apply"),
        "{refused}"
    );
}

#[tokio::test]
async fn row_level_security_is_refused_with_a_database_each() {
    let provider = OrganizationServiceProvider::new()
        .isolation(isolation())
        .row_level_security();

    let error = common::per_organization_with(provider)
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("remove `.row_level_security()`"), "{error}");
}

/// Two servers, each in Acme and in Globex at once, share the central cache and queue: what one
/// caches or locks inside an organization the other sees inside another, and jobs dispatched in
/// either organization on either server run in it, on both servers' workers at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_inside_organizations_share_the_central_cache_and_queue() {
    const EACH: usize = 5;
    let servers = common::servers_on(2, per_organization_servers, DATABASE_STORES).await;
    let (acme, globex) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let acme = organization("Acme", &taylor).await;
            (acme, organization("Globex", &taylor).await)
        })
        .await;

    let writes: Vec<_> = (0..servers.apps.len())
        .flat_map(|server| [(server, acme.clone()), (server, globex.clone())])
        .flat_map(|(server, organization)| {
            (0..EACH).map(move |i| (server, organization.clone(), i))
        })
        .map(|(server, organization, i)| {
            let app = servers.apps[server].clone();
            tokio::spawn(async move {
                app.scope(async || {
                    let key = format!("{}.{server}.{i}", organization.slug);
                    organization
                        .execute(|| async {
                            laravel::cache::put(&key, true, 1.minutes()).await?;
                            WriteNote { body: key.clone() }.dispatch().await
                        })
                        .await
                        .unwrap();
                })
                .await;
            })
        })
        .collect();
    for write in writes {
        write.await.unwrap();
    }
    // One at a time, as the framework's database lock can deadlock on MySQL when servers take
    // one at once: a lock taken in Acme on one server is held in Globex on the other...
    let lock = || laravel::cache::lock("report", 1.minutes());
    let taken = servers
        .on(0, async || {
            acme.execute(|| async { lock()?.acquire().await }).await
        })
        .await;
    let held = servers
        .on(1, async || {
            globex.execute(|| async { lock()?.acquire().await }).await
        })
        .await;
    assert!(taken.unwrap() && !held.unwrap());
    let (first, second) = tokio::join!(
        servers.apps[0].command("queue:work --stop-when-empty"),
        servers.apps[1].command("queue:work --stop-when-empty"),
    );
    first.assert_successful();
    second.assert_successful();

    servers
        .on(1, async || {
            for organization in [&acme, &globex] {
                for (server, i) in (0..2).flat_map(|server| (0..EACH).map(move |i| (server, i))) {
                    let key = format!("{}.{server}.{i}", organization.slug);
                    assert_eq!(laravel::cache::get::<bool>(&key).await.unwrap(), Some(true));
                }
                let notes = organization.execute(|| Note::query().count()).await;
                assert_eq!(notes.unwrap(), 2 * EACH as u64, "{}", organization.name);
            }
            assert_eq!(db::table("jobs").count().await.unwrap(), 0);
            assert_eq!(db::table("failed_jobs").count().await.unwrap(), 0);
        })
        .await;
}

#[laravel::test(app = per_organization)]
async fn the_packages_own_tables_stay_central() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;

    let (members, invited, found) = acme
        .execute(|| async {
            acme.add_member(&dana, Role::Member).await?;
            let link = acme.invite_link().create().await?;
            // The users are central too, which the application's code reaches with `central`...
            let found = central(|| User::find(dana.id)).await?;
            assert!(
                User::find(dana.id).await.is_err(),
                "no users in Acme's database"
            );
            Ok::<_, laravel::Error>((acme.members().await?.len(), link.id, found))
        })
        .await
        .unwrap();

    assert_eq!(members, 2);
    assert!(found.is_some());
    assert!(Invitation::find(invited).await.unwrap().is_some());
    assert!(dana.is_member_of(&acme).await.unwrap());
}

#[laravel::test(app = per_organization)]
async fn organization_migrate_migrates_each_database(app: Application) {
    let taylor = user("Taylor").await;
    organization("Acme", &taylor).await;
    organization("Globex", &taylor).await;

    app.command("organization:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("Migrated Acme (`acme`): 0 migrations")
        .assert_error_output_contains("Migrated Globex (`globex`)");
    app.command("organization:migrate --organization acme")
        .await
        .assert_successful()
        .assert_error_output_missing("Globex");
}

/// Two servers running `organization:migrate` at once, as every pod of a deploy does, take turns
/// for each organization: one makes and migrates its database, and the other then finds nothing
/// to do. Without the lock both make it, and the later fails on PostgreSQL's `create database`, or
/// on a table the other made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_migrating_at_once_take_turns_for_each_organization() {
    let servers = common::servers_with(2, per_organization_servers).await;
    let taylor = servers.on(0, async || user("Taylor").await).await;

    for round in 0..20 {
        // The row alone, as an organization whose database a deploy hasn't made yet...
        let slug = format!("round-{round}");
        servers
            .on(0, async || {
                let created = create!(Organization {
                    name: slug.clone(),
                    owner_id: taylor.id
                });
                without_events(created.into_future()).await.unwrap()
            })
            .await;
        let migrate = format!("organization:migrate --organization {slug}");
        let (first, second) = tokio::join!(
            servers.apps[0].command(&migrate),
            servers.apps[1].command(&migrate),
        );

        let mut ran: Vec<_> = [first, second]
            .iter()
            .map(|migrated| {
                migrated.assert_successful();
                !migrated.error_output().contains(": 0 migrations")
            })
            .collect();
        ran.sort_unstable();
        assert_eq!(ran, [false, true], "round {round}");
    }
}

/// A new organization's listener and an `organization:migrate` on another server take turns too:
/// the command waits while the listener migrates, so the listener's own migration can't fail on
/// a table the command made meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_organizations_listener_and_a_migrate_take_turns() {
    let servers = common::servers_with(2, per_organization_servers).await;
    let taylor = servers.on(0, async || user("Taylor").await).await;
    let (reached, migrate_may_start) = tokio::sync::oneshot::channel();
    let (migrated, listener_may_go_on) = std::sync::mpsc::channel::<()>();
    let app = servers.apps[1].clone();
    let migrate = tokio::spawn(async move {
        migrate_may_start.await.unwrap();
        let result = app.command("organization:migrate").await;
        let _ = migrated.send(());
        result
    });

    let created = servers
        .on(0, async || {
            // The listener's first migration waits until the command on server 1 is done, or a
            // second passed, as it does while the command waits for the lock...
            let held = std::sync::Mutex::new(Some((reached, listener_may_go_on)));
            db::manager().before_executing(move |query| {
                let sql = query.sql.to_lowercase();
                if sql.starts_with("create table")
                    && sql.contains("notes")
                    && let Some((reached, go_on)) = held.lock().unwrap().take()
                {
                    reached.send(()).unwrap();
                    let _ = go_on.recv_timeout(std::time::Duration::from_secs(1));
                }
                Ok(())
            });
            create!(Organization {
                name: "Acme",
                owner_id: taylor.id
            })
            .await
        })
        .await;

    created.unwrap();
    migrate
        .await
        .unwrap()
        .assert_successful()
        .assert_error_output_contains("Migrated Acme (`acme`): 0 migrations");
}

/// One organization's failure doesn't stop the others': the command migrates the rest, names
/// the one that failed and why, and exits non-zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn organization_migrate_goes_on_past_a_failing_organization() {
    let servers = common::servers_with(2, per_organization_servers).await;
    servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            for name in ["Acme", "Globex", "Initech"] {
                let organization = organization(name, &taylor).await;
                // Each set back a deploy, and Globex's notes left behind, so its migration fails...
                organization
                    .execute(|| async {
                        if name != "Globex" {
                            db::query!("drop table notes").statement().await?;
                        }
                        db::table("migrations")
                            .filter(db::col("migration").eq("2026_12_12_000000_create_notes_table"))
                            .delete()
                            .await
                    })
                    .await
                    .unwrap();
            }
        })
        .await;

    let migrated = servers.apps[0].command("organization:migrate").await;

    migrated
        .assert_failed()
        .assert_error_output_contains("Migrated Acme (`acme`): 1 migration.")
        .assert_error_output_contains("Globex (`globex`) failed:")
        .assert_error_output_contains("Migrated Initech (`initech`): 1 migration.")
        .assert_error_output_contains("1 of 3 organizations failed: Globex (`globex`).");
}

/// Safe to run again, as `--seed` does: a note, unless the organization has it.
#[seeder]
pub async fn welcome() -> laravel::Result<()> {
    Note::first_or_create(Note::body.eq("Welcome"), create!(Note { .. })).await?;
    Ok(())
}

fn seeded() -> Application {
    let isolation = isolation().seeder(welcome);
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation)).create()
}

async fn notes(organization: &Organization) -> Vec<String> {
    let notes = organization.execute(|| Note::query().pluck(Note::body));
    notes.await.unwrap()
}

/// A new organization's database is seeded after its migrations, as the organization, and
/// `organization:migrate --seed` seeds every one's again.
#[laravel::test(app = seeded)]
async fn the_seeder_seeds_each_new_database_and_again_with_seed(app: Application) {
    let acme = organization("Acme", &user("Taylor").await).await;
    assert_eq!(notes(&acme).await, ["Welcome"]);
    acme.execute(|| Note::query().delete()).await.unwrap();

    app.command("organization:migrate")
        .await
        .assert_successful();
    assert!(notes(&acme).await.is_empty());
    app.command("organization:migrate --seed")
        .await
        .assert_successful()
        .assert_error_output_contains("Migrated Acme (`acme`): 0 migrations, and seeded.");
    assert_eq!(notes(&acme).await, ["Welcome"]);
}

static HALF_FAILS: AtomicBool = AtomicBool::new(false);

/// Writes a note, then fails once `HALF_FAILS` says so.
#[seeder]
pub async fn half() -> laravel::Result<()> {
    create!(Note { body: "Half" }).await?;
    if HALF_FAILS.load(Ordering::Relaxed) {
        return Err(laravel::Error::msg("the seeder failed halfway"));
    }
    Ok(())
}

fn half_seeded() -> Application {
    let isolation = isolation().seeder(half);
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation)).create()
}

/// The seeder runs in a transaction, so one that fails leaves nothing of what it wrote.
#[laravel::test(app = half_seeded)]
async fn a_failing_seeder_rolls_back(app: Application) {
    let acme = organization("Acme", &user("Taylor").await).await;
    acme.execute(|| Note::query().delete()).await.unwrap();
    HALF_FAILS.store(true, Ordering::Relaxed);

    app.command("organization:migrate --seed")
        .await
        .assert_failed()
        .assert_error_output_contains("the seeder failed halfway");

    assert!(notes(&acme).await.is_empty());
}

static SEEDING: AtomicUsize = AtomicUsize::new(0);
static MOST_AT_ONCE: AtomicUsize = AtomicUsize::new(0);
static WAIT_FOR: AtomicUsize = AtomicUsize::new(1);

/// Takes a tenth of a second, counting how many run at once, after waiting up to five seconds
/// until `WAIT_FOR` have run at once, so a slow runner that starts them apart still overlaps them.
#[seeder]
pub async fn slow() -> laravel::Result<()> {
    let now = SEEDING.fetch_add(1, Ordering::SeqCst) + 1;
    MOST_AT_ONCE.fetch_max(now, Ordering::SeqCst);
    for _ in 0..50 {
        if MOST_AT_ONCE.load(Ordering::SeqCst) >= WAIT_FOR.load(Ordering::SeqCst) {
            break;
        }
        laravel::task::sleep(std::time::Duration::from_millis(100)).await;
    }
    laravel::task::sleep(std::time::Duration::from_millis(100)).await;
    SEEDING.fetch_sub(1, Ordering::SeqCst);
    Ok(())
}

fn slowly_seeded() -> Application {
    let isolation = isolation().seeder(slow);
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation)).create()
}

/// `--parallel 3` migrates and seeds three organizations at once, and no more; without it, one
/// at a time.
#[laravel::test(app = slowly_seeded)]
async fn organization_migrate_takes_organizations_n_at_a_time(app: Application) {
    let taylor = user("Taylor").await;
    for name in ["Acme", "Globex", "Initech", "Umbrella"] {
        organization(name, &taylor).await;
    }

    MOST_AT_ONCE.store(0, Ordering::SeqCst);
    WAIT_FOR.store(3, Ordering::SeqCst);
    app.command("organization:migrate --seed --parallel 3")
        .await
        .assert_successful()
        .assert_error_output_contains("Migrated Umbrella (`umbrella`)");
    assert_eq!(MOST_AT_ONCE.load(Ordering::SeqCst), 3);

    MOST_AT_ONCE.store(0, Ordering::SeqCst);
    WAIT_FOR.store(1, Ordering::SeqCst);
    app.command("organization:migrate --seed")
        .await
        .assert_successful();
    assert_eq!(MOST_AT_ONCE.load(Ordering::SeqCst), 1);
}

/// Carries a note, which a worker reads again from the connection it was read from, Acme's,
/// before `InOrganization` runs.
#[derive(Queueable)]
pub struct EditNote {
    pub note: Note,
}

#[job]
impl EditNote {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(mut self) -> laravel::Result<()> {
        update!(self.note { body: "Edited" }).await.map(drop)
    }
}

/// A worker that never served an organization can't read a job's model of it again, until the
/// workers' tick registers every organization's connection; the server that created the
/// organization registered it then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_register_every_organizations_connection() {
    let servers = common::servers_on(
        2,
        per_organization_servers,
        &[("QUEUE_CONNECTION", "database")],
    )
    .await;
    let (acme, note) = servers
        .on(0, async || {
            let acme = organization("Acme", &user("Taylor").await).await;
            let note = acme.execute(|| create!(Note { body: "Draft" })).await;
            (acme, note.unwrap())
        })
        .await;
    let edit = async |server: usize| {
        let note = note.clone();
        servers
            .on(0, async || {
                acme.execute(|| EditNote { note }.dispatch()).await
            })
            .await
            .unwrap();
        servers.apps[server]
            .command("queue:work --stop-when-empty")
            .await
            .assert_successful();
        servers
            .on(server, async || {
                let failed = db::table("failed_jobs").pluck::<String>("error");
                failed.await.unwrap()
            })
            .await
    };

    let failed = edit(1).await;
    assert!(
        failed.len() == 1
            && failed[0].contains(&format!("`organization_{}` isn't defined", acme.id)),
        "{failed:?}"
    );
    assert_eq!(edit(0).await.len(), 1, "the creating server registered it");
    servers.apps[1]
        .tick("laravel-organization:connections")
        .await
        .unwrap();
    assert_eq!(edit(1).await.len(), 1, "and server 1 once it ticked");
    let notes = servers.on(1, async || notes(&acme).await).await;
    assert_eq!(notes, ["Edited"]);
}

/// The tick runs on queue workers alone, every minute, and as soon as each starts.
#[laravel::test(app = per_organization)]
async fn the_connections_tick_runs_on_workers_from_their_start(app: Application) {
    let ticks = format!("{:?}", *app.resolve::<laravel::task::Ticks>().await);

    assert!(
        ticks.contains(r#"name: "laravel-organization:connections", interval: 60s, jitter: 0ns, immediately: true, run_on_shutdown: false, when: true"#),
        "{ticks}"
    );
}

#[laravel::test(app = common::create)]
async fn organization_migrate_has_nothing_to_do_with_a_shared_database(app: Application) {
    app.command("organization:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("share the database");
}

#[laravel::test(app = per_organization)]
async fn the_purge_drops_the_organizations_database() {
    storage::fake("local").unwrap();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Note { body: "Gone soon" }))
        .await
        .unwrap();
    let name = format!("organization_{}", acme.id);
    assert!(db::manager().configuration(&name).is_ok());

    acme.clone().purge().await.unwrap();

    assert!(db::manager().configuration(&name).is_err());
    assert!(Organization::find(acme.id).await.unwrap().is_none());
}

/// A purge deletes a SQLite database's file with its `-wal` and `-shm`, which the organization's
/// connection keeps while it's open, and drops a PostgreSQL or MySQL one.
#[tokio::test(flavor = "multi_thread")]
async fn the_purge_leaves_nothing_of_the_organizations_database() {
    let servers = common::servers_on(1, per_organization_servers, &[]).await;

    let name = servers
        .on(0, async || {
            storage::fake("local").unwrap();
            let acme = organization("Acme", &user("Taylor").await).await;
            let name = acme.execute(|| async {
                create!(Note { body: "Gone soon" }).await?;
                common::current_database().await
            });
            let name = name.await.unwrap();
            acme.purge().await.unwrap();
            assert!(!servers.database.has(&name).await, "{name}");
            name
        })
        .await;

    let left: Vec<_> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|file| file.starts_with(&format!("{name}.")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A role that isn't a superuser drops an organization's database while a connection it may not
/// end is on it, as an autovacuum worker's may be, which `drop database .. with (force)` refused
/// without `pg_signal_backend`: here a superuser's, which ends a moment later. The role's own,
/// as another server's pool, it ends. On PostgreSQL.
#[tokio::test(flavor = "multi_thread")]
async fn a_role_that_isnt_a_superuser_drops_a_database_another_role_is_on() {
    if !common::database_url().starts_with("postgres") {
        return;
    }
    let database = common::Database::new("organization_role");
    let role = database.name.clone();
    let superuser = url::Url::parse(&database.url).unwrap();
    let mut as_role = superuser.clone();
    as_role.set_username(&role).unwrap();
    as_role.set_password(Some("password")).unwrap();
    // An app without the package, on `database` of the server...
    let on = |url: &url::Url, database: &str| {
        let mut url = url.clone();
        url.set_path(&format!("/{database}"));
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("DATABASE_URL", url.as_str())
            .create()
    };
    let admin = on(&superuser, "postgres");
    let run = async |sql: String| {
        let sql = laravel::db::AssertSqlSafe(sql);
        db::default_connection()?.query(sql).statement().await
    };
    admin
        .scope(async || {
            run(format!(
                r#"create role "{role}" login createdb password 'password'"#
            ))
            .await?;
            run(format!(r#"create database "{role}" owner "{role}""#)).await
        })
        .await
        .unwrap();
    let provider = common::per_organization_servers().dns(laravel_organization::FakeDns::default());
    let app = common::on_database(provider, as_role.as_str()).create();
    app.command("migrate:fresh --force")
        .await
        .assert_successful();
    let (acme, name) = app
        .scope(async || {
            storage::fake("local").unwrap();
            let acme = organization("Acme", &user("Taylor").await).await;
            let name = acme.execute(|| async {
                create!(Note { body: "Gone soon" }).await?;
                common::current_database().await
            });
            let name = name.await.unwrap();
            (acme, name)
        })
        .await;

    let (theirs, ours) = (on(&superuser, &name), on(&as_role, &name));
    for on_it in [&theirs, &ours] {
        let connected = on_it.scope(async || db::query!("select 1").statement().await);
        connected.await.unwrap();
    }
    let ends = theirs.scope(async || {
        db::query!("select pg_sleep(1)").statement().await?;
        db::default_connection()?.close().await;
        Ok::<_, laravel::Error>(())
    });
    let purged = app.scope(async move || acme.purge().await);
    let (ended, purged) = tokio::join!(ends, purged);

    ended.unwrap();
    purged.unwrap();
    assert!(!admin.scope(async || database.has(&name).await).await);
    drop(database);
    admin
        .scope(async || run(format!(r#"drop role "{role}""#)).await)
        .await
        .unwrap();
}

#[laravel::test(app = per_organization_on_a_plan)]
async fn the_plans_limits_count_the_central_tables() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;

    let (seat, last_seat, project, no_project) = acme
        .execute(|| async {
            Ok::<_, laravel::Error>((
                acme.add_member(&dana, Role::Member).await.is_ok(),
                acme.add_member(&sam, Role::Member).await.is_err(),
                create!(acme.projects() { name: "Website" }).await.is_ok(),
                create!(acme.projects() { name: "Docs" }).await.is_err(),
            ))
        })
        .await
        .unwrap();
    assert!(seat && last_seat && project && no_project);
}

/// Named by a slug, as an application may name them, an organization's database can't be put
/// outside its directory: a slug that would, as `../escaped`, is refused before it's made.
#[laravel::test(app = by_slug)]
async fn a_database_named_by_slug_stays_beside_the_others() {
    let taylor = user("Taylor").await;

    let escaped = create!(Organization {
        name: "Escaped",
        slug: "../escaped",
        owner_id: taylor.id
    })
    .await
    .unwrap_err();
    assert!(matches!(
        common::error(&escaped),
        laravel_organization::Error::InvalidSlug { .. }
    ));
    assert!(Organization::all().await.unwrap().is_empty());
}

/// Its organizations' databases named by slug alone, which no test here makes one with.
fn by_slug() -> Application {
    let isolation = DatabasePerOrganization::new()
        .migrations(common::tenant_migrations())
        .database(|organization| organization.slug.clone());
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation)).create()
}

/// Tests at once each borrow a copy of the central database, `{database}_1` and `{database}_2`,
/// whose first organizations have the same id: each organization's database is named after its
/// test's copy, so they don't share one, nor take one named as a copy, or as an organization's
/// outside the tests, `{database}_organization{id}`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_test_names_its_organizations_databases_after_its_copy() {
    let database = common::Database::new("organization_copies");
    let tests = [
        common::refreshing(&database).create(),
        common::refreshing(&database).create(),
    ];

    let mut names = Vec::new();
    for (i, test) in tests.iter().enumerate() {
        let (copy, acme, name) = test
            .scope(async || {
                let copy = common::current_database().await.unwrap();
                let acme = organization("Acme", &user("Taylor").await).await;
                let name = acme
                    .execute(|| async {
                        create!(Note {
                            body: format!("test {i}")
                        })
                        .await?;
                        common::current_database().await
                    })
                    .await
                    .unwrap();
                (copy, acme, name)
            })
            .await;
        assert_eq!(name, format!("{copy}_organization{}", acme.id));
        names.push(name);
    }

    assert_ne!(names[0], names[1]);
    for (i, test) in tests.iter().enumerate() {
        let notes = test
            .scope(async || {
                let acme = Organization::query().first().await.unwrap().unwrap();
                acme.execute(|| Note::query().pluck(Note::body))
                    .await
                    .unwrap()
            })
            .await;
        assert_eq!(notes, [format!("test {i}")]);
    }
}

/// A test may name a database that doesn't exist, as the framework makes its copies on the
/// server without it: an organization's database is made from the copy's connection.
#[tokio::test(flavor = "multi_thread")]
async fn an_organization_is_made_in_a_test_whose_database_doesnt_exist() {
    let database = common::Database::new("organization_unmade");
    let test = common::refreshing(&database).create();

    test.scope(async || {
        let acme = organization("Acme", &user("Taylor").await).await;
        acme.execute(|| create!(Note { body: "Made" }))
            .await
            .unwrap();
        assert!(!database.has(&database.name).await);
    })
    .await;
}

/// Seeds an organization into each test's copy once, for every test on it.
#[seeder]
pub async fn initech() -> laravel::Result<()> {
    organization("Initech", &user("Peter").await).await;
    Ok(())
}

/// An organization's database outlives its test, whose transaction rolls the organization's row
/// back: the next test on the copy drops it when it starts. One whose organization the copy still
/// has, as a `seed_once` seeder's, stays for every test.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_test_on_a_copy_drops_the_organizations_databases_the_last_one_left() {
    let database = common::Database::new("organization_leftovers");
    let first = common::refreshing(&database).seed_once(initech).create();
    let (copy, left, seeded) = first
        .scope(async || {
            let acme = organization("Acme", &user("Taylor").await).await;
            let initech = Organization::query()
                .filter(Organization::slug.eq("initech"))
                .first()
                .await
                .unwrap()
                .unwrap();
            let name = |organization: &Organization| {
                let organization = organization.clone();
                async move {
                    organization
                        .execute(common::current_database)
                        .await
                        .unwrap()
                }
            };
            (
                common::current_database().await.unwrap(),
                name(&acme).await,
                name(&initech).await,
            )
        })
        .await;
    drop(first);

    let second = common::refreshing(&database).seed_once(initech).create();
    second
        .scope(async || {
            // This database's copies are this test's alone, so the second takes the first's...
            assert_eq!(common::current_database().await.unwrap(), copy);
            assert!(!database.has(&left).await, "{left}");
            assert!(database.has(&seeded).await, "{seeded}");
            let initech = Organization::query().first().await.unwrap().unwrap();
            let notes = initech.execute(|| Note::query().count()).await;
            assert_eq!(notes.unwrap(), 0);
        })
        .await;
}

/// One server that could open more connections than the database takes, its central pool and a
/// pool for every organization in use at once, warns when it starts. On PostgreSQL and MySQL:
/// SQLite has no limit.
#[tokio::test]
async fn a_server_that_could_run_the_database_out_of_connections_says_so_when_it_starts() {
    if std::env::var("TEST_DATABASE_URL").is_err() {
        return;
    }
    let servers = common::servers_with(2, || {
        OrganizationServiceProvider::new().isolation(
            DatabasePerOrganization::new()
                .migrations(common::tenant_migrations())
                .pool(|pool| pool.max_connections(500)),
        )
    })
    .await;
    servers
        .on(0, async || {
            organization("Acme", &user("Taylor").await).await
        })
        .await;
    let log = common::Log::default();
    let _logging = tracing::subscriber::set_default(log.clone());

    // Server 1 starts now, with Acme there, and warns from a task of its own...
    servers.on(1, async || ()).await;
    let warned = async {
        while !log
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("One server could open"))
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), warned)
        .await
        .expect("no warning");
    let line = log.0.lock().unwrap().join("\n");
    assert!(line.contains("510 connections"), "{line}");
}

/// A server that starts with row-level security, in a shared database, says when it can't hold: as
/// a superuser, whom no policy applies to, as the tests' own user is, for a table whose policy is
/// still the one from before 0.4, which shows every row with no organization set, and for scoped
/// tables with no policy, as `environments` and `invoice_lines` are here. Here beside
/// the pools' warning, as no other test of this file logs it: a test logging it at once on another
/// thread can leave tracing's cached interest in it stale for this thread's subscriber.
#[tokio::test]
async fn a_server_says_when_row_level_security_cant_hold() {
    if !common::database_url().starts_with("postgres") {
        return;
    }
    let servers = common::servers_with(2, || {
        OrganizationServiceProvider::new().row_level_security()
    })
    .await;
    servers
        .on(0, async || {
            db::query!("drop policy if exists laravel_organization on invoices")
                .statement()
                .await
                .unwrap();
            db::query!(
                "create policy laravel_organization on invoices using (nullif(current_setting('laravel_organization.organization_id', true), '')::bigint is null or organization_id = nullif(current_setting('laravel_organization.organization_id', true), '')::bigint)"
            )
            .statement()
            .await
            .unwrap();
            db::transaction(async |tx| laravel_organization::rls::enable(tx, "tasks").await)
                .await
                .unwrap();
        })
        .await;
    let log = common::Log::default();
    let _logging = tracing::subscriber::set_default(log.clone());

    // Server 1 starts now, and warns from a task of its own...
    servers.on(1, async || ()).await;
    let warned = async {
        while !log
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("The policies of"))
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), warned)
        .await
        .unwrap_or_else(|_| panic!("no warnings: {:?}", log.0.lock().unwrap()));
    let lines = log.0.lock().unwrap().join("\n");
    assert!(
        lines.contains("doesn't apply to the database role"),
        "{lines}"
    );
    assert!(
        lines.contains("The policies of `invoices` are still"),
        "{lines}"
    );
    assert!(
        lines.contains("No row-level security policy protects `environments`, `invoice_lines`, so"),
        "{lines}"
    );
    assert!(!lines.contains("`tasks`"), "{lines}");
}
