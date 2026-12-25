//! Queued jobs with `InOrganization` run in the tenant they were dispatched in, reloaded when they
//! run; a job without it runs in none.

mod common;

use std::sync::Mutex;

use common::{Invoice, Task, organization, user};
use laravel::event::{Event, listener};
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::prelude::*;

/// Creates an invoice in whatever organization is current when it runs.
#[derive(Queueable)]
pub struct CreateInvoice {
    pub number: String,
}

#[job]
impl CreateInvoice {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Invoice {
            number: self.number
        })
        .await?;
        Ok(())
    }
}

/// Marks an invoice of the current organization as paid.
#[derive(Queueable)]
pub struct PayInvoice {
    pub invoice_id: i64,
}

#[job]
impl PayInvoice {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        let mut invoice = Invoice::scoped().find_or_fail(self.invoice_id).await?;
        laravel::model::update!(invoice { paid: true }).await?;
        Ok(())
    }
}

/// Carries the invoice itself, which the worker would reload by its key alone.
#[derive(Queueable)]
pub struct PayCarriedInvoice {
    pub invoice: Invoice,
}

#[job]
impl PayCarriedInvoice {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(mut self) -> laravel::Result<()> {
        laravel::model::update!(self.invoice { paid: true }).await?;
        Ok(())
    }
}

/// Creates a task in whatever project is current when it runs.
#[derive(Queueable)]
pub struct CreateTask {
    pub title: String,
}

#[job]
impl CreateTask {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Task { title: self.title }).await?;
        Ok(())
    }
}

static SEEN: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());

/// Records which organization is current when it runs.
#[derive(Queueable)]
pub struct RecordTenant;

#[job]
impl RecordTenant {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) {
        let current = Organization::current().map(|organization| organization.slug);
        SEEN.lock().unwrap().push(current);
    }
}

static RECORDED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// What the jobs tagged `tag` recorded, in order.
fn recorded(tag: &str) -> Vec<String> {
    RECORDED
        .lock()
        .unwrap()
        .iter()
        .filter(|(by, _)| by == tag)
        .map(|(_, what)| what.clone())
        .collect()
}

fn record(tag: String, what: String) {
    RECORDED.lock().unwrap().push((tag, what));
}

/// Records the names of the organization and project current when it runs, or why it failed.
#[derive(Queueable)]
pub struct RecordNames {
    pub tag: String,
}

#[job]
impl RecordNames {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) {
        let organization = Organization::current().map(|organization| organization.name);
        let project = Project::current().map(|project| project.name);
        record(self.tag, format!("{organization:?} {project:?}"));
    }

    async fn failed(self, error: &laravel::Error) {
        record(self.tag, error.to_string());
    }
}

/// Counts the current organization's invoices, without `InOrganization`.
#[derive(Queueable)]
pub struct CountInvoices {
    pub tag: String,
}

#[job]
impl CountInvoices {
    async fn handle(self) -> laravel::Result<()> {
        let count = Invoice::scoped().count().await?;
        record(self.tag, count.to_string());
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) {
        record(self.tag, error.to_string());
    }
}

fn database_queue() -> Application {
    common::configure()
        .with_env("QUEUE_CONNECTION", "database")
        .create()
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty")
        .await
        .assert_successful();
}

#[laravel::test(app = database_queue)]
async fn a_job_runs_in_the_organization_it_was_dispatched_in(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    acme.execute(|| {
        CreateInvoice {
            number: "A-1".into(),
        }
        .dispatch()
    })
    .await
    .unwrap();
    globex
        .execute(|| {
            CreateInvoice {
                number: "G-1".into(),
            }
            .dispatch()
        })
        .await
        .unwrap();
    RecordTenant.dispatch().await.unwrap();
    assert!(Organization::current().is_none());

    work(&app).await;

    let ours = acme
        .execute(|| Invoice::scoped().pluck(Invoice::number))
        .await
        .unwrap();
    assert_eq!(ours, ["A-1"]);
    let theirs = globex
        .execute(|| Invoice::scoped().pluck(Invoice::number))
        .await
        .unwrap();
    assert_eq!(theirs, ["G-1"]);
    // A job dispatched outside any organization runs outside one...
    assert_eq!(SEEN.lock().unwrap().as_slice(), [None]);
}

#[laravel::test(app = database_queue)]
async fn a_job_finds_its_rows_in_its_organization(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let ours = acme
        .execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();
    let theirs = globex
        .execute(|| create!(Invoice { number: "G-1" }))
        .await
        .unwrap();

    acme.execute(|| {
        PayInvoice {
            invoice_id: ours.id,
        }
        .dispatch()
    })
    .await
    .unwrap();
    // Globex's key, queued from Acme, finds nothing there...
    acme.execute(|| {
        PayInvoice {
            invoice_id: theirs.id,
        }
        .dispatch()
    })
    .await
    .unwrap();
    work(&app).await;

    assert!(
        acme.execute(|| Invoice::scoped().first())
            .await
            .unwrap()
            .unwrap()
            .paid
    );
    assert!(
        !globex
            .execute(|| Invoice::scoped().first())
            .await
            .unwrap()
            .unwrap()
            .paid
    );
}

/// The worker reloads a carried model by its key alone, which the guard can't tell from a
/// cross-tenant read, so the job fails instead of reading any organization's row.
#[laravel::test(app = database_queue)]
async fn a_job_that_carries_a_scoped_model_fails_closed(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invoice = acme
        .execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();

    acme.execute(|| PayCarriedInvoice { invoice }.dispatch())
        .await
        .unwrap();
    work(&app).await;

    assert!(
        !acme
            .execute(|| Invoice::scoped().first())
            .await
            .unwrap()
            .unwrap()
            .paid
    );
}

#[laravel::test(app = database_queue)]
async fn a_job_runs_in_the_project_it_was_dispatched_in(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();

    website
        .execute(|| {
            CreateTask {
                title: "Launch".into(),
            }
            .dispatch()
        })
        .await
        .unwrap();
    docs.execute(|| {
        CreateTask {
            title: "Write".into(),
        }
        .dispatch()
    })
    .await
    .unwrap();
    work(&app).await;

    let launched = website
        .execute(|| Task::scoped().pluck(Task::title))
        .await
        .unwrap();
    assert_eq!(launched, ["Launch"]);
    let written = docs
        .execute(|| Task::scoped().pluck(Task::title))
        .await
        .unwrap();
    assert_eq!(written, ["Write"]);
}

/// Jobs dispatched by two `execute`s at once each run in their own organization.
#[laravel::test(app = database_queue)]
async fn jobs_dispatched_by_executes_at_once_run_in_their_own(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    let dispatch = |organization: &Organization, number: &str| {
        let (organization, number) = (organization.clone(), number.to_owned());
        async move {
            organization
                .execute(|| async {
                    laravel::task::sleep(std::time::Duration::from_millis(20)).await;
                    CreateInvoice { number }.dispatch().await
                })
                .await
                .unwrap();
        }
    };
    tokio::join!(dispatch(&acme, "A-1"), dispatch(&globex, "G-1"));
    work(&app).await;

    let ours = acme
        .execute(|| Invoice::scoped().pluck(Invoice::number))
        .await
        .unwrap();
    assert_eq!(ours, ["A-1"]);
    let theirs = globex
        .execute(|| Invoice::scoped().pluck(Invoice::number))
        .await
        .unwrap();
    assert_eq!(theirs, ["G-1"]);
}

/// A job dispatched in a request carries the organization's key but not the request's IP address,
/// so neither `jobs` nor `failed_jobs` keeps it; the audit log has it for what the request did.
#[laravel::test(app = database_queue)]
async fn a_job_dispatched_in_a_request_carries_no_ip_address(app: Application) {
    let taylor = user("Taylor").await;
    organization("Acme", &taylor).await;

    app.post("/jobs/dispatch")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok();

    let payloads = laravel::db::table("jobs")
        .pluck::<String>("payload")
        .await
        .unwrap();
    assert_eq!(payloads.len(), 1);
    assert!(
        payloads[0].contains("laravel_organization.organization")
            && !payloads[0].contains("127.0.0.1")
            && !payloads[0].contains("laravel_organization.ip"),
        "{}",
        payloads[0]
    );
}

/// The payload carries the organization's and project's keys alone, not their rows, and the job
/// reads them again when it runs, so it sees a rename made after it was dispatched.
#[laravel::test(app = database_queue)]
async fn a_job_sees_its_organization_and_project_as_they_are_when_it_runs(app: Application) {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.settings_mut()
        .set("billing.secret", "s3cret")
        .await
        .unwrap();
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();

    let tag = "renamed".to_owned();
    website
        .execute(|| RecordNames { tag }.dispatch())
        .await
        .unwrap();
    let payloads = laravel::db::table("jobs")
        .pluck::<String>("payload")
        .await
        .unwrap();
    assert!(
        !payloads[0].contains("s3cret") && !payloads[0].contains("Acme"),
        "{}",
        payloads[0]
    );
    laravel::model::update!(acme {
        name: "Acme Renamed"
    })
    .await
    .unwrap();
    laravel::model::update!(website { name: "Site" })
        .await
        .unwrap();
    work(&app).await;

    assert_eq!(
        recorded("renamed"),
        [r#"Some("Acme Renamed") Some("Site")"#]
    );
}

/// A job whose organization was trashed, suspended or deleted since it was dispatched, or whose
/// project was trashed, fails for good instead of running in it.
/// A job run inside `execute`'s work, as a test's `app.job` runs it, reloads its organization
/// too, for itself alone: `execute`'s stays as it was.
#[laravel::test(app = common::create)]
async fn a_job_run_inside_execute_sees_its_organization_as_it_is_now(app: Application) {
    let acme = organization("Acme", &user("Taylor").await).await;

    acme.execute(|| async {
        let mut renamed = acme.clone();
        laravel::model::update!(renamed { name: "Acme Inc" }).await?;
        let job = RecordNames {
            tag: "inside execute".into(),
        };
        app.job(job).await.assert_succeeded();
        let current = Organization::current().map(|organization| organization.name);
        record("inside execute".into(), format!("{current:?}"));
        Ok(())
    })
    .await
    .unwrap();

    assert_eq!(
        recorded("inside execute"),
        [r#"Some("Acme Inc") None"#, r#"Some("Acme")"#]
    );
}

#[laravel::test(app = database_queue)]
async fn a_job_whose_tenant_is_gone_or_suspended_fails(app: Application) {
    let taylor = user("Taylor").await;
    let mut trashed = organization("Trashed", &taylor).await;
    let mut suspended = organization("Suspended", &taylor).await;
    let deleted = organization("Deleted", &taylor).await;
    let kept = organization("Kept", &taylor).await;
    let mut website = create!(kept.projects() { name: "Website" }).await.unwrap();

    for (organization, tag) in [
        (&trashed, "trashed"),
        (&suspended, "suspended"),
        (&deleted, "deleted"),
    ] {
        let tag = tag.to_owned();
        organization
            .execute(|| RecordNames { tag }.dispatch())
            .await
            .unwrap();
    }
    let tag = "project".to_owned();
    website
        .execute(|| RecordNames { tag }.dispatch())
        .await
        .unwrap();
    trashed.trash().await.unwrap();
    suspended.suspend().await.unwrap();
    deleted.clone().delete().await.unwrap();
    website.trash().await.unwrap();
    work(&app).await;

    let gone = |level: &str, id: i64| {
        format!(
            "The {level} this job was dispatched in, {id}, is trashed or deleted, so it won't run."
        )
    };
    assert_eq!(recorded("trashed"), [gone("organization", trashed.id)]);
    assert_eq!(recorded("deleted"), [gone("organization", deleted.id)]);
    assert_eq!(recorded("project"), [gone("project", website.id)]);
    let suspension = recorded("suspended");
    assert!(
        suspension.len() == 1 && suspension[0].starts_with("Suspended is suspended"),
        "{suspension:?}"
    );
}

/// Without `InOrganization`, a job dispatched inside an organization runs in none, and its scoped
/// queries fail closed with an error that names the fix.
#[laravel::test(app = database_queue)]
async fn a_job_without_in_organization_runs_in_none(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();

    let tag = "outside".to_owned();
    acme.execute(|| CountInvoices { tag }.dispatch())
        .await
        .unwrap();
    work(&app).await;

    let outside = recorded("outside");
    assert!(
        outside.len() == 1 && outside[0].contains("`laravel_organization::InOrganization`"),
        "{outside:?}"
    );
}

/// Records that it ran, or why it failed, with `InOrganization`'s options its fields name.
#[derive(Queueable)]
pub struct RecordWith {
    pub tag: String,
    pub delete_when_missing: bool,
    pub release_when_suspended: bool,
}

#[job(tries = 3)]
impl RecordWith {
    fn middleware(&self) -> InOrganization {
        let mut middleware = InOrganization;
        if self.delete_when_missing {
            middleware = middleware.delete_when_missing();
        }
        if self.release_when_suspended {
            middleware = middleware.release_when_suspended(10.minutes());
        }
        middleware
    }

    async fn handle(self) {
        record(self.tag, "ran".into());
    }

    async fn failed(self, error: &laravel::Error) {
        record(self.tag, error.to_string());
    }
}

/// A job may be deleted instead when its organization or project is trashed or deleted, and put
/// back on the queue while its organization is suspended; what its options don't cover still
/// fails for good.
#[laravel::test(app = database_queue)]
async fn a_job_may_be_deleted_when_its_tenant_is_missing_and_wait_out_a_suspension(
    app: Application,
) {
    let taylor = user("Taylor").await;
    let mut trashed = organization("Trashed", &taylor).await;
    let mut suspended = organization("Suspended", &taylor).await;
    let deleted = organization("Deleted", &taylor).await;
    let kept = organization("Kept", &taylor).await;
    let mut website = create!(kept.projects() { name: "Website" }).await.unwrap();

    let dispatch = async |tenant: &Organization, tag: &str, delete: bool, release: bool| {
        let job = RecordWith {
            tag: tag.to_owned(),
            delete_when_missing: delete,
            release_when_suspended: release,
        };
        tenant.execute(|| job.dispatch()).await.unwrap();
    };
    dispatch(&trashed, "trashed, deleted", true, false).await;
    dispatch(&deleted, "deleted, deleted", true, true).await;
    dispatch(&suspended, "suspended, released", true, true).await;
    dispatch(&suspended, "suspended, failed", true, false).await;
    dispatch(&trashed, "trashed, failed", false, true).await;
    let job = RecordWith {
        tag: "project, deleted".into(),
        delete_when_missing: true,
        release_when_suspended: false,
    };
    website.execute(|| job.dispatch()).await.unwrap();
    trashed.trash().await.unwrap();
    suspended.suspend().await.unwrap();
    deleted.clone().delete().await.unwrap();
    website.trash().await.unwrap();
    work(&app).await;

    for tag in ["trashed, deleted", "deleted, deleted", "project, deleted"] {
        assert!(recorded(tag).is_empty(), "{tag}: {:?}", recorded(tag));
    }
    assert!(recorded("suspended, released").is_empty());
    let failed = recorded("suspended, failed");
    assert!(
        failed.len() == 1 && failed[0].starts_with("Suspended is suspended"),
        "{failed:?}"
    );
    assert_eq!(
        recorded("trashed, failed"),
        [format!(
            "The organization this job was dispatched in, {}, is trashed or deleted, so it won't run.",
            trashed.id
        )]
    );
    let failed_jobs = laravel::db::table("failed_jobs").count().await.unwrap();
    assert_eq!(failed_jobs, 2, "only the two that failed");
    assert_eq!(
        laravel::db::table("jobs").count().await.unwrap(),
        1,
        "the released one waits"
    );

    suspended.unsuspend().await.unwrap();
    app.travel(11.minutes());
    work(&app).await;
    assert_eq!(recorded("suspended, released"), ["ran"]);
    assert_eq!(laravel::db::table("jobs").count().await.unwrap(), 0);
}

/// An event an organization's work dispatches.
#[derive(Event, Queueable)]
pub struct Pinged {
    pub tag: String,
}

/// The same, with every listener run as it's dispatched.
#[derive(Event, Queueable)]
#[event(at_dispatch)]
pub struct PingedAtDispatch {
    pub tag: String,
}

/// Records, under the event's tag and `how`, the organization current when a listener runs.
fn record_organization(tag: &str, how: &str) {
    let organization = Organization::current().map(|organization| organization.name);
    record(format!("{tag}, {how}"), format!("{organization:?}"));
}

/// A queued listener with `InOrganization`, registered with `listen`, as discovery registers one.
pub struct HeldListener;

#[listener(queued)]
impl HeldListener {
    fn middleware(_: &Pinged) -> InOrganization {
        InOrganization
    }

    async fn handle(event: Event<Pinged>) {
        record_organization(&event.tag, "held");
    }
}

/// The same, registered with `listen_at_dispatch`.
pub struct AtDispatchListener;

#[listener(queued)]
impl AtDispatchListener {
    fn middleware(_: &Pinged) -> InOrganization {
        InOrganization
    }

    async fn handle(event: Event<Pinged>) {
        record_organization(&event.tag, "at dispatch");
    }
}

/// A queued listener of the `#[event(at_dispatch)]` event, registered with `listen`.
pub struct EventAtDispatchListener;

#[listener(queued)]
impl EventAtDispatchListener {
    fn middleware(_: &PingedAtDispatch) -> InOrganization {
        InOrganization
    }

    async fn handle(event: Event<PingedAtDispatch>) {
        record_organization(&event.tag, "event at dispatch");
    }
}

fn database_queue_with_listeners() -> Application {
    common::configure()
        .with_env("QUEUE_CONNECTION", "database")
        .with_events(|events, _| {
            events
                .listen(HeldListener)
                .listen_at_dispatch(AtDispatchListener)
                .listen(EventAtDispatchListener)
                .listen(async |event: Event<Pinged>| {
                    record_organization(&event.tag, "not queued");
                });
        })
        .create()
}

/// A queued listener of an event dispatched inside `execute` runs in its organization when it runs
/// at dispatch, by `listen_at_dispatch` or `#[event(at_dispatch)]`: its job is made then, and pushed
/// once the transaction commits. Otherwise a transaction holds the event, and laravel-rust 0.5.0
/// makes the job when it commits, outside `execute`'s work: in none when the work's own transaction
/// (or row-level security's) commits, and in the outer organization when an outer transaction does,
/// as the README says, and so does a listener that isn't queued. A fix in laravel-rust fails the
/// held assertions.
#[laravel::test(app = database_queue_with_listeners)]
async fn a_queued_listener_runs_in_executes_organization_when_it_runs_at_dispatch(
    app: Application,
) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let dispatch = |tag: &str| {
        let tag = tag.to_owned();
        async move {
            Pinged { tag: tag.clone() }.dispatch().await?;
            PingedAtDispatch { tag }.dispatch().await
        }
    };

    acme.execute(|| dispatch("plain")).await.unwrap();
    acme.execute(|| laravel::db::transaction(async |_| dispatch("its own transaction").await))
        .await
        .unwrap();
    acme.make_current();
    laravel::db::transaction(async |_| globex.execute(|| dispatch("an outer transaction")).await)
        .await
        .unwrap();
    Organization::forget_current();
    work(&app).await;

    let (acme, globex, none) = (r#"Some("Acme")"#, r#"Some("Globex")"#, "None");
    for (tag, held, theirs) in [
        ("plain", acme, acme),
        ("its own transaction", none, acme),
        ("an outer transaction", acme, globex),
    ] {
        assert_eq!(recorded(&format!("{tag}, held")), [held], "{tag}");
        assert_eq!(recorded(&format!("{tag}, not queued")), [held], "{tag}");
        assert_eq!(recorded(&format!("{tag}, at dispatch")), [theirs], "{tag}");
        assert_eq!(
            recorded(&format!("{tag}, event at dispatch")),
            [theirs],
            "{tag}"
        );
    }
}
