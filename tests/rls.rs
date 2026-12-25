//! PostgreSQL row-level security, behind the guard: the policies `rls::enable` creates keep a
//! request, a job and `execute` to their organization's rows even with the guard off, refuse every
//! query with no organization set but inside `rls::bypass`, and a pooled connection goes back
//! without the tenant. On MySQL and SQLite, it changes nothing.

mod common;

use common::{Invoice, InvoiceLine, Task, User, organization, user};
use laravel::db;
use laravel::model::create;
use laravel::queue::{Queueable, job};
use laravel::rate_limit::Limit;
use laravel::storage;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{OrganizationServiceProvider, rls};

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

/// A request that fails rolls back what it wrote, as Laravel's `DB::transaction` does for an
/// exception, and one that answers commits it, whatever its status, as an attempt counter's
/// `429`. On MySQL and SQLite there's no request transaction, so both writes stay.
#[laravel::test(app = with_rls)]
async fn a_request_that_fails_rolls_its_writes_back(app: Application) {
    let (taylor, acme, _) = world().await;

    app.post("/rls/failing-write")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_status(422);
    app.post("/rls/answered-write")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_status(429);
    let numbers = acme
        .execute(|| {
            Invoice::scoped()
                .order_by(Invoice::id)
                .pluck(Invoice::number)
        })
        .await
        .unwrap();
    if postgres() {
        assert_eq!(numbers, ["A-1", "A-2"]);
    } else {
        assert_eq!(numbers, ["A-1", "F-1", "A-2"]);
    }
}

/// A request that calls `rls::commit_even_on_error` keeps its writes though it fails, in its
/// organization: the next request that fails rolls back as ever, and Globex sees none of it.
/// The test's one pinned connection would hang on a second one taken for the write.
#[laravel::test(app = with_rls)]
async fn a_request_that_commits_even_on_error_keeps_its_writes(app: Application) {
    let (taylor, acme, globex) = world().await;

    for path in ["/rls/kept-write", "/rls/failing-write"] {
        app.post(path)
            .header("x-organization", "acme")
            .acting_as(&taylor)
            .await
            .assert_status(422);
    }
    let numbers = |organization: Organization| async move {
        organization
            .execute(|| {
                Invoice::scoped()
                    .order_by(Invoice::id)
                    .pluck(Invoice::number)
            })
            .await
            .unwrap()
    };
    if postgres() {
        assert_eq!(numbers(acme).await, ["A-1", "K-1"]);
    } else {
        assert_eq!(numbers(acme).await, ["A-1", "K-1", "F-1"]);
    }
    assert_eq!(numbers(globex).await, ["G-1"]);
}

/// A code lookup counts in a request that fails, though the `database` cache store writes the
/// count in the request's transaction: a code that finds nothing is a `404`, and past the
/// user's limit a `429`.
#[laravel::test(app = with_rls_and_a_database_cache)]
async fn a_code_lookup_counts_in_a_request_that_fails(app: Application) {
    let (taylor, _, _) = world().await;
    let look_up = || {
        app.get("/rls/codes/WXYZ-0000")
            .header("x-organization", "acme")
            .acting_as(&taylor)
    };
    for _ in 0..3 {
        look_up().await.assert_not_found();
    }
    look_up().await.assert_status(429);
}

fn with_rls_and_a_database_cache() -> Application {
    let provider = OrganizationServiceProvider::new()
        .row_level_security()
        .invitation_code_limits(Limit::per_hour(3), Limit::per_hour(50));
    common::configure_with(provider)
        .with_env("CACHE_STORE", "database")
        .create()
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

/// What the role row-level security applies to reads of the invoices, with the guard off.
async fn invoices_as_the_role() -> laravel::Result<Vec<String>> {
    without_organization_scope(
        Invoice::query()
            .order_by(Invoice::id)
            .pluck(Invoice::number),
    )
    .await
}

/// The rest of the test's transaction runs as a role row-level security applies to, as an
/// application's own role, which isn't a superuser, does.
async fn as_the_role() {
    db::query!("set local role laravel_organization_rls")
        .statement()
        .await
        .unwrap();
}

/// With no organization set, a query of a protected table fails, naming where to run it, rather
/// than come back empty: a command's or a job's without one, and a request's in an app that
/// hasn't turned it on for requests.
#[laravel::test(app = common::create)]
async fn with_no_organization_set_a_protected_table_refuses_and_says_what_to_do(app: Application) {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (taylor, _, globex) = world().await;
    as_the_role().await;

    // In savepoints, so the refusals don't end the test's transaction...
    let read = db::transaction(async |_| invoices_as_the_role().await)
        .await
        .unwrap_err();
    assert!(
        read.to_string().contains("No organization is set")
            && read.to_string().contains("rls::bypass"),
        "{read}"
    );
    let id = globex.id;
    let written = db::transaction(async |tx| {
        db::query!(
            tx,
            "insert into invoices (organization_id, number, paid) values ({id}, 'G-2', false)"
        )
        .insert()
        .await
    })
    .await
    .unwrap_err();
    assert!(written.to_string().contains("`invoices`"), "{written}");

    app.get("/rls/invoices")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_server_error();
}

/// Reads and writes across organizations run inside `rls::bypass`, which also turns the guard
/// off; an `execute` inside it is held to its organization again.
#[laravel::test(app = with_rls)]
async fn the_bypass_reaches_every_organizations_rows() {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (_, acme, globex) = world().await;
    as_the_role().await;

    let every = rls::bypass(|| {
        Invoice::query()
            .order_by(Invoice::id)
            .pluck(Invoice::number)
    })
    .await
    .unwrap();
    assert_eq!(every, ["A-1", "G-1"]);
    let id = globex.id;
    rls::bypass(|| async {
        db::query!(
            "insert into invoices (organization_id, number, paid) values ({id}, 'G-2', false)"
        )
        .insert()
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    let inside = rls::bypass(|| acme.execute(invoices_as_the_role))
        .await
        .unwrap();
    assert_eq!(inside, ["A-1"]);
    // ...and once it's over, nothing is set again.
    let after = db::transaction(async |_| invoices_as_the_role().await).await;
    assert!(after.is_err(), "{after:?}");
}

/// The purge and the export set the organization they're for, so the role gets its rows, and no
/// one else's, with nothing set around them.
#[laravel::test(app = with_rls)]
async fn the_purge_and_the_export_reach_their_organizations_rows() {
    if !postgres() {
        return;
    }
    storage::fake("local").unwrap();
    rls_role().await;
    let (_, acme, globex) = world().await;
    // A line, whose foreign keys don't cascade, as the invoices' does past the policy...
    db::transaction(async |tx| rls::enable(tx, "invoice_lines").await)
        .await
        .unwrap();
    acme.execute(|| async {
        let invoice = Invoice::scoped().first().await?.expect("Acme's invoice");
        create!(InvoiceLine {
            invoice_id: invoice.id,
            description: "Hours"
        })
        .await
    })
    .await
    .unwrap();
    as_the_role().await;

    let export = acme.export().await.unwrap();
    let numbers: Vec<_> = export["invoices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|invoice| invoice["number"].clone())
        .collect();
    assert_eq!(numbers, [json!("A-1")]);
    assert_eq!(export["invoice_lines"].as_array().unwrap().len(), 1);

    acme.purge().await.unwrap();
    let left = rls::bypass(|| {
        Invoice::query()
            .order_by(Invoice::id)
            .pluck(Invoice::number)
    })
    .await
    .unwrap();
    assert_eq!(left, ["G-1"], "Acme's invoice is gone, Globex's stays");
    assert!(Organization::find(globex.id).await.unwrap().is_some());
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

/// A bypass that doesn't finish, as one a timeout drops, leaves nothing set for the rest of the
/// transaction it was in: its savepoint rolls back before the transaction's next statement.
#[laravel::test(app = with_rls)]
async fn a_bypass_dropped_midway_leaves_nothing_set() {
    if !postgres() {
        return;
    }
    rls_role().await;
    let (_, acme, _) = world().await;
    as_the_role().await;

    let inside = std::sync::Mutex::new(Vec::new());
    let after = acme
        .execute(|| async {
            let unfinished = rls::bypass(|| async {
                *inside.lock().unwrap() = invoices_as_the_role().await?;
                std::future::pending::<laravel::Result<()>>().await
            });
            let dropped =
                tokio::time::timeout(std::time::Duration::from_millis(100), unfinished).await;
            assert!(dropped.is_err());
            invoices_as_the_role().await
        })
        .await
        .unwrap();
    assert_eq!(*inside.lock().unwrap(), ["A-1", "G-1"]);
    assert_eq!(after, ["A-1"]);
}
