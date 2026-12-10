//! PostgreSQL row-level security, behind the guard: the policies `rls::enable` creates keep a
//! request, a job and `execute` to their organization's rows even with the guard off, and a
//! pooled connection goes back without the tenant. On MySQL and SQLite, it changes nothing.

mod common;

use common::{Invoice, Task, User, organization, user};
use laravel::db;
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::testing::prelude::*;
use laravel_organization::OrganizationServiceProvider;
use laravel_organization::prelude::*;

fn postgres() -> bool {
    common::database_url().starts_with("postgres")
}

fn with_rls() -> Application {
    common::configure_with(OrganizationServiceProvider::new().row_level_security()).create()
}

/// A role that row-level security applies to, which the test's superuser can't be.
async fn rls_role() {
    db::query!(
        "do $$ begin create role laravel_organization_rls nologin; exception when duplicate_object then null; end $$"
    )
    .statement()
    .await
    .unwrap();
    db::query!("grant usage on schema public to laravel_organization_rls")
        .statement()
        .await
        .unwrap();
    db::query!(
        "grant select, insert, update, delete on all tables in schema public to laravel_organization_rls"
    )
    .statement()
    .await
    .unwrap();
    db::query!("grant usage on all sequences in schema public to laravel_organization_rls")
        .statement()
        .await
        .unwrap();
}

/// Acme and Globex, an invoice each, and Taylor in both.
async fn world() -> (User, Organization, Organization) {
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
    (taylor, acme, globex)
}

#[laravel::test(app = with_rls)]
async fn a_request_runs_with_its_organization_set(app: Application) {
    let (taylor, acme, _) = world().await;

    if !postgres() {
        // Nothing to set, and requests work as ever...
        app.get("/dashboard")
            .header("x-organization", "acme")
            .acting_as(&taylor)
            .await
            .assert_ok();
        return;
    }
    let response = app
        .get("/rls/setting")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await;
    response
        .assert_ok()
        .assert_json_path("setting", acme.id.to_string());

    // The connection goes back to the pool without it...
    let rows = db::query!(
        "select current_setting('laravel_organization.organization_id', true) as setting",
    )
    .select()
    .await
    .unwrap();
    let left: Option<String> = rows[0].try_get("setting").unwrap();
    assert!(left.as_deref().is_none_or(str::is_empty), "{left:?}");
}

#[laravel::test(app = with_rls)]
async fn the_policy_keeps_a_request_to_its_organization_with_the_guard_off(app: Application) {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (taylor, _, _) = world().await;

    app.get("/rls/invoices")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(json!(["A-1"]));
    app.get("/rls/invoices")
        .header("x-organization", "globex")
        .acting_as(&taylor)
        .await
        .assert_json(json!(["G-1"]));
}

#[laravel::test(app = common::create)]
async fn without_the_request_setting_it_the_policy_lets_every_row_through(app: Application) {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (taylor, _, _) = world().await;

    // An app that hasn't turned it on, a command, a job or a migration...
    app.get("/rls/invoices")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_json(json!(["A-1", "G-1"]));
}

#[laravel::test(app = with_rls)]
async fn the_policy_refuses_writes_to_another_organization() {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (_, acme, globex) = world().await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let theirs = create!(globex.projects() { name: "Website" })
        .await
        .unwrap();
    for project in [&website, &theirs] {
        project
            .execute(|| create!(Task { title: "Launch" }))
            .await
            .unwrap();
    }

    let (acme_id, globex_id) = (acme.id.to_string(), globex.id);
    // The guard is off, so the policy is all that decides...
    let outcome = without_organization_scope(db::transaction(async |tx| {
        db::query!(tx, "select set_config('laravel_organization.organization_id', {acme_id}, true)")
            .select()
            .await?;
        db::query!(tx, "set local role laravel_organization_rls").statement().await?;
        let tasks = db::query!(tx, "select title from tasks").select().await?.len();
        let written = db::transaction(async |tx| {
            db::query!(
                tx,
                "insert into invoices (organization_id, number, paid) values ({globex_id}, 'G-2', false)"
            )
            .insert()
            .await
        })
        .await;
        db::query!(tx, "reset role").statement().await?;
        Ok::<_, laravel::Error>((tasks, written.is_err()))
    }))
    .await
    .unwrap();

    assert_eq!(
        outcome,
        (1, true),
        "one task of Acme's projects, and no insert for Globex"
    );
}

#[laravel::test(app = common::create)]
async fn enable_needs_a_scoped_table() {
    let refused = db::transaction(async |tx| laravel_organization::rls::enable(tx, "users").await)
        .await
        .unwrap_err();
    assert!(matches!(
        common::error(&refused),
        laravel_organization::Error::NotScoped { .. }
    ));
}

/// Enabling a table's policy again replaces it, and the first time looks it up rather than
/// dropping it `if exists`, which made PostgreSQL log a notice on every migrate.
#[laravel::test(app = common::create)]
async fn enabling_again_replaces_the_policy() {
    if !postgres() {
        return;
    }
    let table = "invoices";
    let policies = db::transaction(async |tx| {
        laravel_organization::rls::enable(tx, "invoices").await?;
        laravel_organization::rls::disable(tx, "invoices").await?;
        laravel_organization::rls::enable(tx, "invoices").await?;
        laravel_organization::rls::enable(tx, "invoices").await?;
        Ok::<_, laravel::Error>(
            db::query!(tx, "select 1 from pg_policies where tablename = {table}")
                .select()
                .await?
                .len(),
        )
    })
    .await
    .unwrap();
    assert_eq!(policies, 1);
}

static SEEN: std::sync::Mutex<Vec<Vec<String>>> = std::sync::Mutex::new(Vec::new());

/// Records the invoices the policy shows it, with the guard off.
#[derive(Queueable)]
pub struct RecordInvoices;

#[job]
impl RecordInvoices {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        let numbers = common::rls_invoices().await?.0;
        SEEN.lock().unwrap().push(numbers);
        Ok(())
    }
}

fn with_rls_and_a_queue() -> Application {
    common::configure_with(OrganizationServiceProvider::new().row_level_security())
        .with_env("QUEUE_CONNECTION", "database")
        .create()
}

/// A job with `InOrganization` runs with its organization set, as a request does, so the policy
/// keeps it to that organization's rows with the guard off.
#[laravel::test(app = with_rls_and_a_queue)]
async fn a_job_runs_with_its_organization_set(app: Application) {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (_, acme, globex) = world().await;

    acme.execute(|| RecordInvoices.dispatch()).await.unwrap();
    globex.execute(|| RecordInvoices.dispatch()).await.unwrap();
    app.command("queue:work --stop-when-empty")
        .await
        .assert_successful();

    assert_eq!(*SEEN.lock().unwrap(), [["A-1"], ["G-1"]]);
}

/// `execute`'s work runs with its organization set, an `execute` inside another's with its own and
/// the outer one's again after, and a failed one's writes roll back.
#[laravel::test(app = with_rls)]
async fn execute_runs_with_its_organization_set() {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (_, acme, globex) = world().await;
    let invoices = || async { Ok(common::rls_invoices().await?.0) };

    let (outer, inner, again) = acme
        .execute(|| async {
            let outer = invoices().await?;
            let inner = globex.execute(invoices).await?;
            Ok((outer, inner, invoices().await?))
        })
        .await
        .unwrap();
    assert_eq!(
        (outer, inner, again),
        (
            vec!["A-1".to_owned()],
            vec!["G-1".to_owned()],
            vec!["A-1".to_owned()]
        )
    );

    let failed = acme
        .execute(|| async {
            create!(Invoice { number: "A-2" }).await?;
            Err::<(), _>(laravel::abort_with(500, "the work failed"))
        })
        .await;
    assert!(failed.is_err());
    let numbers = acme
        .execute(|| Invoice::scoped().pluck(Invoice::number))
        .await
        .unwrap();
    assert_eq!(numbers, ["A-1"]);
    // ...and the connection is left without it...
    let left = common::rls_setting().await.unwrap().0["setting"].clone();
    assert!(left.as_str().is_none_or(str::is_empty), "{left}");
}

/// Inside a transaction, as a request's is with row-level security, `execute`s at once are two
/// savepoints of it, so one fails: run them one at a time there.
#[laravel::test(app = with_rls)]
async fn executes_at_once_inside_a_transaction_fail() {
    if !postgres() {
        return;
    }
    let (_, acme, globex) = world().await;

    let read = |organization: &Organization| {
        let organization = organization.clone();
        async move {
            organization
                .execute(|| async {
                    laravel::task::sleep(std::time::Duration::from_millis(20)).await;
                    Invoice::scoped().pluck(Invoice::number).await
                })
                .await
        }
    };
    let (ours, theirs) = db::transaction(async |_| Ok(tokio::join!(read(&acme), read(&globex))))
        .await
        .unwrap();
    let failed: Vec<_> = [ours, theirs].into_iter().filter_map(Result::err).collect();
    assert!(
        failed.len() == 1 && failed[0].to_string().contains("concurrently"),
        "{failed:?}"
    );
}
