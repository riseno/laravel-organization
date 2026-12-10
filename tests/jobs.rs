//! Queued jobs keep the tenant they were dispatched in, and reload the scoped models they carry.

mod common;

use std::sync::Mutex;

use common::{Invoice, Task, organization, user};
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;

/// Creates an invoice in whatever organization is current when it runs.
#[derive(Queueable)]
pub struct CreateInvoice {
    pub number: String,
}

#[job]
impl CreateInvoice {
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
    async fn handle(self) {
        let current = Organization::current().map(|organization| organization.slug);
        SEEN.lock().unwrap().push(current);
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
        .unwrap()
        .unwrap();
    docs.execute(|| {
        CreateTask {
            title: "Write".into(),
        }
        .dispatch()
    })
    .await
    .unwrap()
    .unwrap();
    work(&app).await;

    let launched = website
        .execute(|| Task::scoped().pluck(Task::title))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(launched, ["Launch"]);
    let written = docs
        .execute(|| Task::scoped().pluck(Task::title))
        .await
        .unwrap()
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
