//! A test app: users, invoices scoped to the organization, tasks scoped to the project, and
//! routes behind `IdentifyOrganization`, on SQLite in memory.

#![allow(dead_code, reason = "each test file uses some of these")]

use laravel::auth::{Auth, Authenticatable, Authenticate, Authenticated, RememberToken};
use laravel::config::database::Source;
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::http::{Download, Request, StatusCode};
use laravel::model::{self, HasMany, create, model, update};
use laravel::queue::{Queueable, job};
use laravel::routing::{Params, Router};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::{Rule, Rules, Valid, ValidatesRequest};
use laravel_organization::prelude::*;
use laravel_organization::{
    DatabasePerOrganization, ExportFile, FakeDns, OrganizationServiceProvider, leave_impersonation,
};
use serde_json::{Value, json};

laravel::db::migrations!(fn migrations = "tests/migrations");
laravel::db::migrations!(fn project_migrations = "tests/project-migrations");
laravel::db::migrations!(pub fn tenant_migrations = "tests/tenant-migrations");

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[has_many]
    pub invoices: HasMany<Invoice>,
}

impl HasOrganizations for User {}

/// An invoice's line, whose foreign key to the invoice doesn't cascade. Declared before `Invoice`,
/// so a purge, which meets the tables in reverse, tries the invoices first and has to come back.
#[belongs_to_organization]
#[model]
pub struct InvoiceLine {
    pub id: i64,
    pub organization_id: i64,
    pub invoice_id: i64,
    pub description: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[belongs_to_organization]
#[model]
pub struct Invoice {
    pub id: i64,
    pub organization_id: i64,
    pub user_id: Option<i64>,
    pub number: String,
    #[default]
    pub paid: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A note, only in an organization's own database, with `DatabasePerOrganization`.
#[belongs_to_organization]
#[model]
pub struct Note {
    pub id: i64,
    pub organization_id: i64,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// An organization's employee, as stancl's tenant users: a plain model whose table is in each
/// organization's own database alone, with `DatabasePerOrganization`.
#[laravel_organization::in_organization_database]
#[model]
pub struct Employee {
    pub id: i64,
    pub email: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[belongs_to_project]
#[model]
pub struct Task {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// An application's own level below projects: its members' roles inherit from the project, and
/// its rows belong to the current project.
#[belongs_to_project]
#[model(route_key = "slug")]
pub struct Environment {
    pub id: i64,
    pub organization_id: i64,
    pub project_id: i64,
    pub owner_id: i64,
    pub name: String,
    pub slug: String,
    #[default]
    pub settings: Value,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenant for Environment {
    const LEVEL: &'static str = "environment";

    fn organization_id(&self) -> i64 {
        self.organization_id
    }

    fn owner_id(&self) -> i64 {
        self.owner_id
    }

    fn parents(&self) -> Vec<(&'static str, i64)> {
        vec![
            (Project::LEVEL, self.project_id),
            (Organization::LEVEL, self.organization_id),
        ]
    }
}

pub fn configure() -> ApplicationBuilder {
    configure_with(OrganizationServiceProvider::<User>::new())
}

pub fn configure_with(provider: OrganizationServiceProvider<User>) -> ApplicationBuilder {
    base(provider).with_migrations(project_migrations())
}

/// The app with a provider whose `DatabasePerOrganization` puts the scoped models' tables in each
/// organization's database, so the central one gets no project models' tables.
pub fn per_organization_with(provider: OrganizationServiceProvider<User>) -> ApplicationBuilder {
    base(provider)
}

/// A database for each organization, named after the test's copy, so tests at once don't share
/// one.
pub fn isolation() -> DatabasePerOrganization {
    DatabasePerOrganization::new().migrations(tenant_migrations())
}

/// The app with a database for each organization.
pub fn per_organization() -> Application {
    per_organization_with(OrganizationServiceProvider::new().isolation(isolation())).create()
}

/// A provider for `servers_with` with a database for each organization, named after the servers'
/// own, `{database}_organization{id}`, the same on each, which `Servers` drops.
pub fn per_organization_servers() -> OrganizationServiceProvider<User> {
    OrganizationServiceProvider::new().isolation(isolation())
}

/// The app with `ORGANIZATION_PROJECTS=false`, without the tables of project models.
pub fn organizations_only() -> ApplicationBuilder {
    base(OrganizationServiceProvider::<User>::new()).with_env("ORGANIZATION_PROJECTS", "false")
}

fn base(provider: OrganizationServiceProvider<User>) -> ApplicationBuilder {
    // No test asks the network: a test that verifies domains publishes records on `dns::fake()`...
    with_dns(provider.dns(FakeDns::default()))
}

/// The app with the provider's own `Dns`, which the others replace with a fake.
pub fn with_dns(provider: OrganizationServiceProvider<User>) -> ApplicationBuilder {
    on_database(provider, &database_url()).refresh_database()
}

/// The app on the database at `url`, without a test's transaction around it.
pub fn on_database(provider: OrganizationServiceProvider<User>, url: &str) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("DATABASE_URL", url), ("APP_URL", "http://example.test")])
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .with_migrations(migrations())
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_views(|views, _| {
            views.namespace("test", laravel::embed!("tests/views"));
        })
        .with_middleware(|_middleware, _| {
            #[cfg(feature = "inertia")]
            _middleware.web(|web| {
                web.append(laravel::inertia::middleware(Inertia));
            });
        })
        .with_routing(|routing, _| {
            routing.web(routes);
            routing.channels(|channel| {
                channel.organizations();
            });
        })
}

/// Several servers of one application: an `Application` each, with its own pool and container,
/// on one database of their own, which they commit to for real, as separate servers share theirs.
pub struct Servers {
    pub apps: Vec<Application>,
    /// Dropped after the apps, with their organizations' databases.
    pub database: Database,
}

/// `n` servers on a new, migrated database.
pub async fn servers(n: usize) -> Servers {
    servers_with(n, OrganizationServiceProvider::new).await
}

/// `n` servers, each with the provider `provider` makes, on a new, migrated database.
pub async fn servers_with(
    n: usize,
    provider: fn() -> OrganizationServiceProvider<User>,
) -> Servers {
    servers_on(n, provider, &[]).await
}

/// `n` servers, each with the provider `provider` makes and the environment `envs`, on a new,
/// migrated database. Its organizations' own databases, named after it by default, are
/// dropped with it.
pub async fn servers_on(
    n: usize,
    provider: fn() -> OrganizationServiceProvider<User>,
    envs: &[(&str, &str)],
) -> Servers {
    let database = Database::new("organization_servers");
    let apps: Vec<Application> = (0..n)
        .map(|_| {
            on_database(provider().dns(FakeDns::default()), &database.url)
                .with_envs(envs.iter().copied())
                .with_migrations(project_migrations())
                .create()
        })
        .collect();
    apps[0]
        .command("migrate:fresh --force")
        .await
        .assert_successful();
    Servers { apps, database }
}

impl Servers {
    /// Runs `work` on server `i`, as a request to it would.
    pub async fn on<T>(&self, i: usize, work: impl AsyncFnOnce() -> T) -> T {
        self.apps[i].scope(work).await
    }
}

/// An app with a database for each organization, named by default, that refreshes `database` as
/// a test's does: each borrows a copy of it of its own, made if it's missing.
pub fn refreshing(database: &Database) -> ApplicationBuilder {
    on_database(
        per_organization_servers().dns(FakeDns::default()),
        &database.url,
    )
    .with_migrations(project_migrations())
    .refresh_database()
}

/// A database of the test's own, which the test needn't make: a SQLite file in the temp
/// directory, or a database on `TEST_DATABASE_URL`'s server. Dropped with every database named
/// after it, its test copies and its organizations', when the value drops.
pub struct Database {
    pub url: String,
    /// Its name, a SQLite file's stem.
    pub name: String,
    place: Place,
}

/// Where a test's database lives, to delete it afterwards.
enum Place {
    File(String),
    /// The server's URL.
    Server(String),
}

impl Database {
    /// A database named `{prefix}_{process}_{n}`.
    pub fn new(prefix: &str) -> Self {
        static DATABASES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let name = format!(
            "{prefix}_{}_{}",
            std::process::id(),
            DATABASES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        match std::env::var("TEST_DATABASE_URL") {
            Ok(url) => {
                let (server, _) = url.rsplit_once('/').expect("the URL names a database");
                Self {
                    url: format!("{server}/{name}"),
                    place: Place::Server(server.to_owned()),
                    name,
                }
            }
            Err(_) => {
                let file = std::env::temp_dir().join(format!("{name}.sqlite"));
                let file = file.to_string_lossy().into_owned();
                Self {
                    url: format!("sqlite://{file}?mode=rwc&journal_mode=wal&busy_timeout=20000"),
                    place: Place::File(file),
                    name,
                }
            }
        }
    }

    /// Whether the database `name` is there, beside this one, as the server's own database reads
    /// it on a connection of its own: MySQL reads `information_schema` in the test's transaction
    /// as it was at the transaction's first read.
    pub async fn has(&self, name: &str) -> bool {
        let Place::Server(server) = &self.place else {
            return std::env::temp_dir().join(format!("{name}.sqlite")).exists();
        };
        let postgres = server.starts_with("postgres");
        let mut config = laravel::db::default_connection()
            .unwrap()
            .configuration()
            .clone();
        let own = if postgres { "postgres" } else { "mysql" };
        config.source = Source::Url(format!("{server}/{own}"));
        let connection = laravel::db::manager().connect(config).unwrap();
        let sql = if postgres {
            "select 1 from pg_database where datname = $1"
        } else {
            "select 1 from information_schema.schemata where schema_name = ?"
        };
        let rows = connection.query(sql).bind(name).select().await.unwrap();
        connection.close().await;
        !rows.is_empty()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let (server, name) = match &self.place {
            Place::File(file) => {
                // Its file, with its `-wal` and `-shm`, and its copies' and organizations',
                // `{stem}_*.sqlite`...
                let path = std::path::Path::new(file);
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                let entries = std::fs::read_dir(path.parent().expect("a directory"));
                for entry in entries.into_iter().flatten().flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with(&format!("{stem}."))
                        || name.starts_with(&format!("{stem}_"))
                    {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
                return;
            }
            Place::Server(server) => (server.clone(), self.name.clone()),
        };
        // On a runtime of its own, as `drop` can't await, and from the server's own database, as
        // a database can't be dropped from inside it, with its organizations' beside it...
        let dropped = std::thread::spawn(move || {
            let postgres = server.starts_with("postgres");
            let app = Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_env(
                    "DATABASE_URL",
                    format!("{server}/{}", if postgres { "postgres" } else { "mysql" }),
                )
                .create();
            let list = if postgres {
                "select datname::text as name from pg_database where datname = $1 or datname like $2"
            } else {
                "select schema_name as name from information_schema.schemata where schema_name = ? or schema_name like ?"
            };
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime to drop the database")
                .block_on(app.scope(async || {
                    let connection = laravel::db::default_connection()?;
                    let rows = connection
                        .query(list)
                        .bind(name.as_str())
                        .bind(format!("{name}\\_%"))
                        .select()
                        .await?;
                    for row in rows.iter() {
                        let database: String = row.try_get("name")?;
                        let sql = if postgres {
                            format!("drop database if exists \"{database}\" with (force)")
                        } else {
                            format!("drop database if exists `{database}`")
                        };
                        connection
                            .query(laravel::db::AssertSqlSafe(sql))
                            .statement()
                            .await?;
                    }
                    Ok::<_, laravel::Error>(())
                }))
        });
        if let Ok(Err(error)) = dropped.join() {
            eprintln!("couldn't drop the test's database: {error}");
        }
    }
}

/// The name of the database the default connection is on: a test's copy, for one that refreshes
/// the database, or an organization's inside `execute`. A SQLite file's stem.
pub async fn current_database() -> laravel::Result<String> {
    let connection = laravel::db::default_connection()?;
    let sql = match connection.driver() {
        laravel::db::Driver::Postgres => "select current_database()",
        laravel::db::Driver::Sqlite => "select file from pragma_database_list where name = 'main'",
        _ => "select database()",
    };
    let name: String = connection.query(sql).scalar().await?.unwrap_or_default();
    Ok(match connection.driver() {
        laravel::db::Driver::Sqlite => std::path::Path::new(&name)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        _ => name,
    })
}

/// SQLite in memory, or the server `TEST_DATABASE_URL` names, as CI's MySQL and PostgreSQL jobs
/// do: `mysql://root:password@127.0.0.1/organization`.
pub fn database_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| "sqlite::memory:".to_owned())
}

pub fn create() -> Application {
    configure().create()
}

fn routes(route: &mut Router) {
    route
        .middleware((Authenticate, IdentifyOrganization))
        .group(|route| {
            route.get("/dashboard", whoami);
            route.get("/{organization}/dashboard", whoami);
            route.get("/{organization}/settings", settings);
            route.get("/{organization}/projects/{project}", whoami);
            route
                .get("/{organization}/members", whoami)
                .middleware(RequireRole(Role::Admin));
            route
                .get("/{organization}/audits", whoami)
                .middleware(RequireRole(Role::custom("auditor")));
            route
                .get("/{organization}/invoices/edit", whoami)
                .middleware(RequirePermission("invoices:update"));
            route
                .get("/{organization}/projects/{project}/settings", whoami)
                .middleware(RequireRole(Role::Admin));
            route
                .get("/{organization}/projects/{project}/tasks/new", whoami)
                .middleware(RequirePermission("tasks:create"));
            route.get(
                "/{organization}/projects/{project}/environments/{environment}",
                environment,
            );
            route.get("/invoices", invoices);
            route.post("/invoices", store_invoice);
            route.put("/invoices/{invoice}", update_invoice);
            route.post("/unscoped-invoices", store_unscoped_invoice);
            route.get("/slow-invoices", slow_invoices);
            route.get("/invoices/{invoice}", invoice);
            route.get("/bound/{invoice}", bound_invoice);
            route.get("/current", current_organization);
            route.get("/view", whoami_view);
            route.get("/log-context", log_context);
            route.get("/notes", notes);
            route.get("/rls/setting", rls_setting);
            route.get("/rls/invoices", rls_invoices);
            route.post("/rls/failing-write", failing_write);
            route.post("/rls/answered-write", answered_write);
            route.post("/rls/kept-write", kept_write);
            route.get("/rls/codes/{code}", show_code);
            route.get("/exports/download", download_export);
            route.post("/jobs/dispatch", dispatch_job);
            route.post("/impersonate/{member}", impersonate);
            route.post("/members/{member}/remove", remove_member);
            #[cfg(feature = "inertia")]
            route.get("/page", page);
            #[cfg(feature = "inertia")]
            route.get("/notes/page", notes_page);
            #[cfg(feature = "inertia")]
            route.get("/notes/page/outside-execute", notes_page_outside_execute);
        });
    // Before sign-in: the organization by its host, path or header, without a user...
    route
        .middleware(IdentifyOrganization::guests())
        .group(|route| {
            route.get("/welcome", whoami);
            route.get("/{organization}/welcome", whoami);
            route.get("/welcome/current", current_organization);
            route.get("/welcome/view", whoami_view);
            route.get("/welcome/log-context", log_context);
            route.get("/welcome/invoices", invoices);
            route.get("/welcome/notes", notes);
            route.get("/welcome/rls", rls_setting);
            #[cfg(feature = "inertia")]
            route.get("/welcome/page", page);
            route
                .post("/welcome/sign-in", sign_in_member)
                .middleware(ScopeSession);
            route
                .get("/welcome/member", signed_in_member)
                .middleware(ScopeSession);
        });
    route
        .get("/unidentified-session", whoami)
        .middleware(ScopeSession);
    route
        .middleware((Authenticate, ProtectFromImpersonation))
        .group(|route| {
            route.put("/user/password", me);
        });
    route.post("/role-form", role_form);
    // A code's page, open to guests, and its accept, as an app's "join with a code" has them...
    route.get("/codes/{code}", show_code);
    route
        .post("/codes/{code}/accept", accept_code)
        .middleware(Authenticate);
    route
        .get("/{organization}/unidentified", whoami)
        .middleware((Authenticate, RequireRole(Role::Admin)));
    route
        .get("/{organization}/unauthenticated", whoami)
        .middleware(IdentifyOrganization);
    route.middleware(Authenticate).group(|route| {
        route.post("/organizations/{organization}/switch", switch);
        route.get("/account", account);
        route.get("/me", me);
        route.get("/banner", banner);
        route.post("/impersonation/leave", leave_impersonation::<User>);
    });
}

/// What a code invites to, as the page before joining shows it.
pub async fn show_code(
    Params(code): Params<String>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    let invitation = Invitation::find_by_code_or_fail(&request, &code).await?;
    Ok(Json(json!({
        "organization_id": invitation.organization_id,
        "role": invitation.role,
        "metadata": invitation.metadata,
    })))
}

/// Joins with a code.
pub async fn accept_code(
    user: Authenticated<User>,
    Params(code): Params<String>,
    request: Request,
) -> laravel::Result<&'static str> {
    Invitation::find_by_code_or_fail(&request, &code)
        .await?
        .accept(&*user)
        .await?;
    Ok("joined")
}

/// Signs a member of the organization's own database in, as an application's login does: by
/// their key in a new session.
pub async fn sign_in_member(request: Request) -> laravel::Result<&'static str> {
    let session = request.session()?;
    session.regenerate()?;
    session.put("member_id", 1);
    Ok("signed in")
}

/// The member the session signed in, and the organization.
pub async fn signed_in_member(request: Request) -> laravel::Result<Json<Value>> {
    Ok(Json(json!({
        "organization": Organization::current().map(|organization| organization.slug),
        "member_id": request.session()?.get::<i64>("member_id"),
    })))
}

/// Signs in as a member of the current organization.
pub async fn impersonate(
    auth: Auth<User>,
    Current(organization): Current<Organization>,
    Params(member): Params<i64>,
) -> laravel::Result<&'static str> {
    let member = User::find_or_fail(member).await?;
    auth.impersonate(&organization, &member).await?;
    Ok("impersonating")
}

pub async fn remove_member(
    Current(organization): Current<Organization>,
    Params(member): Params<i64>,
) -> laravel::Result<&'static str> {
    let member = User::find_or_fail(member).await?;
    organization.remove_member(&member).await?;
    Ok("removed")
}

/// The signed-in user's name.
pub async fn me(user: Authenticated<User>) -> String {
    user.name.clone()
}

/// A page with the impersonation banner.
pub async fn banner() -> laravel::view::View {
    laravel::view::view("test::banner", laravel::view::data! {})
}

/// The current organization's and project's slugs.
pub async fn whoami() -> Json<Value> {
    Json(json!({
        "organization": Organization::current().map(|organization| organization.slug),
        "project": Project::current().map(|project| project.slug),
    }))
}

/// The organization the request set for row-level security, on PostgreSQL.
pub async fn rls_setting() -> laravel::Result<Json<Value>> {
    let rows = laravel::db::query!(
        "select current_setting('laravel_organization.organization_id', true) as setting"
    )
    .select()
    .await?;
    let setting: Option<String> = rows[0].try_get("setting")?;
    Ok(Json(json!({ "setting": setting })))
}

/// Every invoice PostgreSQL shows a role that row-level security applies to, with the guard
/// off: what's left to keep the organizations apart is the policy.
pub async fn rls_invoices() -> laravel::Result<Json<Vec<String>>> {
    laravel::db::query!("set role laravel_organization_rls")
        .statement()
        .await?;
    let numbers = without_organization_scope(
        Invoice::query()
            .order_by(Invoice::id)
            .pluck(Invoice::number),
    )
    .await;
    laravel::db::query!("reset role").statement().await?;
    Ok(Json(numbers?))
}

/// Writes an invoice, then fails.
pub async fn failing_write() -> laravel::Result<String> {
    create!(Invoice { number: "F-1" }).await?;
    Err(laravel::abort(422))
}

/// Writes an invoice it keeps, then fails, as a counted sign-in attempt does.
pub async fn kept_write() -> laravel::Result<String> {
    create!(Invoice { number: "K-1" }).await?;
    laravel_organization::rls::commit_even_on_error();
    Err(laravel::abort(422))
}

/// Writes an invoice, then answers a `429` itself, as an attempt counter does.
pub async fn answered_write() -> laravel::Result<(StatusCode, &'static str)> {
    create!(Invoice { number: "A-2" }).await?;
    Ok((StatusCode::TOO_MANY_REQUESTS, "Too many attempts."))
}

/// A job, which `/jobs/dispatch` queues as a request would.
#[derive(Queueable)]
pub struct Queued;

#[job]
impl Queued {
    async fn handle(self) {}
}

/// Queues a job in the request.
pub async fn dispatch_job() -> laravel::Result<&'static str> {
    Queued.dispatch().await?;
    Ok("Queued.")
}

/// The download of the export the cache keeps, as an application gives one it kept.
pub async fn download_export() -> laravel::Result<Download> {
    let file: Option<ExportFile> = laravel::cache::get("export").await?;
    file.expect("an export in the cache").download().await
}

/// The current organization's notes.
pub async fn notes() -> laravel::Result<Json<Vec<String>>> {
    Ok(Json(
        Note::scoped().order_by(Note::id).pluck(Note::body).await?,
    ))
}

/// The organization the request's log lines carry.
pub async fn log_context() -> Json<Value> {
    Json(json!({ "organization_id": laravel::context::get::<i64>("organization_id") }))
}

pub async fn whoami_view() -> laravel::Result<laravel::view::View> {
    Ok(laravel::view::view("test::whoami", laravel::view::data! {}))
}

#[cfg(feature = "inertia")]
pub struct Inertia;

#[cfg(feature = "inertia")]
impl laravel::inertia::Middleware for Inertia {}

#[cfg(feature = "inertia")]
pub async fn page() -> laravel::inertia::Page {
    laravel::inertia::render("Dashboard", laravel::inertia::props! {})
}

/// A page whose lazy prop reads the organization's notes in `execute`, as the README says.
#[cfg(feature = "inertia")]
pub async fn notes_page(Current(organization): Current<Organization>) -> laravel::inertia::Page {
    laravel::inertia::render(
        "Notes",
        laravel::inertia::props! {
            notes => laravel::inertia::try_lazy(move || async move {
                organization
                    .execute(|| Note::scoped().order_by(Note::id).pluck(Note::body))
                    .await
            }),
        },
    )
}

/// A page whose lazy prop reads them as it would in the handler.
#[cfg(feature = "inertia")]
pub async fn notes_page_outside_execute() -> laravel::inertia::Page {
    laravel::inertia::render(
        "Notes",
        laravel::inertia::props! {
            notes => laravel::inertia::try_lazy(|| async {
                Note::scoped().order_by(Note::id).pluck(Note::body).await
            }),
        },
    )
}

pub async fn invoices() -> laravel::Result<Json<Vec<String>>> {
    let invoices = Invoice::scoped().order_by(Invoice::id).get().await?;
    Ok(Json(
        invoices.into_iter().map(|invoice| invoice.number).collect(),
    ))
}

/// The current organization and its invoices, read on either side of a pause, so concurrent
/// requests interleave.
pub async fn slow_invoices() -> laravel::Result<Json<Value>> {
    let before = Organization::current().map(|organization| organization.slug);
    laravel::task::sleep(std::time::Duration::from_millis(20)).await;
    let invoices = Invoice::scoped()
        .order_by(Invoice::id)
        .pluck(Invoice::number)
        .await?;
    let after = Organization::current().map(|organization| organization.slug);
    Ok(Json(
        json!({ "before": before, "after": after, "invoices": invoices }),
    ))
}

/// An invoice's number is unique within its organization, and its project is one of the
/// organization's.
#[laravel::input]
#[validate(authenticated)]
pub struct StoreInvoice {
    #[validate(required, unique(Invoice::number, filter = Invoice::tenant_scope()))]
    pub number: String,
    #[validate(exists(Project::id, filter = Project::tenant_scope()))]
    pub project_id: Option<i64>,
}

pub async fn store_invoice(Valid(input): Valid<StoreInvoice>) -> laravel::Result<String> {
    Ok(create!(Invoice {
        number: input.number
    })
    .await?
    .number)
}

/// The same rules, from a `rules` function, keeping the invoice's own number.
#[laravel::input]
pub struct UpdateInvoice {
    pub number: String,
    pub project_id: Option<i64>,
}

impl ValidatesRequest for UpdateInvoice {
    async fn authorize(request: &Request) -> laravel::Result<bool> {
        request.authenticated().await
    }

    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        let invoice = request
            .route("invoice")
            .and_then(|id| id.parse::<i64>().ok());
        Ok(rules
            .field(
                "number",
                (
                    Rule::required(),
                    Rule::unique_in_organization(Invoice::number).ignore(invoice),
                ),
            )
            .field("project_id", [Rule::exists_in_organization(Project::id)]))
    }
}

pub async fn update_invoice(
    Scoped(mut invoice): Scoped<Invoice>,
    Valid(input): Valid<UpdateInvoice>,
) -> laravel::Result<String> {
    update!(invoice {
        number: input.number
    })
    .await?;
    Ok(invoice.number)
}

/// A form with a role, as an invitation's or a role change's is.
#[laravel::input]
#[validate(anyone)]
pub struct RoleForm {
    #[validate(required)]
    pub role: Role,
}

pub async fn role_form(Valid(input): Valid<RoleForm>) -> String {
    input.role.to_string()
}

/// The framework's `unique` without the tenant scope, which the guard refuses.
#[laravel::input]
#[validate(authenticated)]
pub struct StoreUnscopedInvoice {
    #[validate(required, unique(Invoice::number))]
    pub number: String,
}

pub async fn store_unscoped_invoice(Valid(input): Valid<StoreUnscopedInvoice>) -> String {
    input.number
}

pub async fn environment(Scoped(environment): Scoped<Environment>) -> String {
    environment.name
}

pub async fn invoice(Scoped(invoice): Scoped<Invoice>) -> String {
    invoice.number
}

/// Plain route model binding, which the guard refuses for a scoped model.
pub async fn bound_invoice(invoice: Invoice) -> String {
    invoice.number
}

pub async fn current_organization(Current(organization): Current<Organization>) -> String {
    organization.name
}

/// The organization the route names, bound by its slug, as a settings page might take it.
pub async fn settings(organization: Organization) -> String {
    organization.name
}

pub async fn switch(
    user: Authenticated<User>,
    organization: Organization,
) -> laravel::Result<&'static str> {
    user.switch_to(&organization).await?;
    Ok("switched")
}

/// The organization the session keeps, on a page without `IdentifyOrganization`.
pub async fn account(user: Authenticated<User>) -> laravel::Result<Json<Value>> {
    let organization = user.current_organization().await?;
    Ok(Json(json!({
        "organization": organization.map(|organization| organization.slug),
    })))
}

pub async fn user(name: &str) -> User {
    create!(User {
        name,
        email: format!("{}@example.com", name.to_lowercase()),
        password: "password",
    })
    .await
    .unwrap()
}

pub async fn organization(name: &str, owner: &User) -> Organization {
    create!(Organization {
        name,
        owner_id: owner.id
    })
    .await
    .unwrap()
}

/// Fails unless the guard or the hooks refused the query that would have reached another
/// organization's row.
pub fn refused(result: laravel::Result<()>) {
    let failure = result.expect_err("reached another organization's row");
    assert!(
        matches!(
            error(&failure),
            laravel_organization::Error::UnscopedQuery { .. }
                | laravel_organization::Error::CrossTenantWrite { .. }
        ),
        "{failure}"
    );
}

/// The organization's error, from a `laravel::Error`.
pub fn error(error: &laravel::Error) -> laravel_organization::Error {
    error
        .downcast_ref::<laravel_organization::Error>()
        .unwrap_or_else(|| panic!("not an organization error: {error}"))
        .clone()
}

/// The log lines of the package's own target, on this thread.
#[derive(Clone, Default)]
pub struct Log(pub std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for Log {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() == "laravel_organization" {
            let mut line = format!("{} ", event.metadata().level());
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    line += &format!("{field}={value:?} ");
                },
            );
            self.0.lock().unwrap().push(line);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}
