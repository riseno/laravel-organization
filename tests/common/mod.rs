//! A test app: users, invoices scoped to the organization, tasks scoped to the project, and
//! routes behind `IdentifyOrganization`, on SQLite in memory.

#![allow(dead_code, reason = "each test file uses some of these")]

use laravel::auth::{Authenticatable, Authenticate, Authenticated, RememberToken};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::model::{self, HasMany, create, model};
use laravel::routing::Router;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_organization::OrganizationServiceProvider;
use laravel_organization::prelude::*;
use serde_json::{Value, json};

laravel::db::migrations!(pub fn migrations = "tests/migrations");

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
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

#[belongs_to_project]
#[model]
pub struct Task {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

pub fn configure() -> ApplicationBuilder {
    configure_with(OrganizationServiceProvider::<User>::new())
}

pub fn configure_with(provider: OrganizationServiceProvider<User>) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://example.test"),
        ])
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
        })
        .refresh_database()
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
            route.get("/{organization}/projects/{project}", whoami);
            route.get("/invoices", invoices);
            route.get("/invoices/{invoice}", invoice);
            route.get("/bound/{invoice}", bound_invoice);
            route.get("/current", current_organization);
            route.get("/view", whoami_view);
            #[cfg(feature = "inertia")]
            route.get("/page", page);
        });
    route
        .post("/organizations/{organization}/switch", switch)
        .middleware(Authenticate);
}

/// The current organization's and project's slugs.
pub async fn whoami() -> Json<Value> {
    Json(json!({
        "organization": Organization::current().map(|organization| organization.slug),
        "project": Project::current().map(|project| project.slug),
    }))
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

pub async fn invoices() -> laravel::Result<Json<Vec<String>>> {
    let invoices = Invoice::scoped().order_by(Invoice::id).get().await?;
    Ok(Json(
        invoices.into_iter().map(|invoice| invoice.number).collect(),
    ))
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

pub async fn switch(
    user: Authenticated<User>,
    organization: Organization,
) -> laravel::Result<&'static str> {
    user.switch_to(&organization).await?;
    Ok("switched")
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

/// The organization's error, from a `laravel::Error`.
pub fn error(error: &laravel::Error) -> laravel_organization::Error {
    error
        .downcast_ref::<laravel_organization::Error>()
        .unwrap_or_else(|| panic!("not an organization error: {error}"))
        .clone()
}
