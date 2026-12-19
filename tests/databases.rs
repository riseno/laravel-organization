//! A database for each organization: made and migrated with the organization, its requests and
//! `execute` on it, the package's own tables and the framework's stores still central, its pool,
//! `organization:migrate`, and dropped with the purge.

mod common;

use common::{Note, User, organization, user};
use laravel::config::{cache, queue};
use laravel::db;
use laravel::feature::{HasFeatures, flag};
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::prelude::*;
use laravel_organization::{DatabasePerOrganization, OrganizationServiceProvider, Plan, central};

/// Each test app's organizations' databases have names of their own, so tests running at once
/// on one server don't share them.
fn isolation() -> DatabasePerOrganization {
    let run = laravel::str::random(8).to_lowercase();
    DatabasePerOrganization::new()
        .migrations(common::tenant_migrations())
        .database(move |organization| format!("organization_test_{run}_{}", organization.id))
}

fn per_organization() -> Application {
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation())).create()
}

/// The framework's database stores, which name no connection, so the provider points them at the
/// central one.
fn with_database_stores() -> Application {
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation()))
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

#[flag]
pub fn exports(_organization: &Organization) -> bool {
    false
}

/// With a plan, whose limits count the central tables from inside an organization.
fn per_organization_on_a_plan() -> Application {
    let provider = OrganizationServiceProvider::new()
        .isolation(isolation())
        .plans([Plan::new("team").seats(2).max("projects", 1)]);
    common::per_organization(provider).create()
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
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation()))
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
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation))
        .with_env("DB_MAX_CONNECTIONS", "20")
        .create()
}

#[tokio::test]
async fn row_level_security_is_refused_with_a_database_each() {
    let provider = OrganizationServiceProvider::new()
        .isolation(isolation())
        .row_level_security();

    let error = common::per_organization(provider)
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

/// Each server's provider, with organizations' databases named after the servers' own, so they
/// are dropped with it.
fn per_organization_servers() -> OrganizationServiceProvider<User> {
    OrganizationServiceProvider::new()
        .isolation(DatabasePerOrganization::new().migrations(common::tenant_migrations()))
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

#[laravel::test(app = common::create)]
async fn organization_migrate_has_nothing_to_do_with_a_shared_database(app: Application) {
    app.command("organization:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("share the database");
}

#[laravel::test(app = per_organization)]
async fn the_purge_drops_the_organizations_database() {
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
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation)).create()
}
