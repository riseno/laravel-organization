//! The demo's models, routes and handlers.

use laravel::auth::{Auth, Authenticatable, Authenticate, Authenticated, RememberToken};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::http::middleware::PreventRequestForgery;
use laravel::model::{self, create, model};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_organization::prelude::*;
use laravel_organization::{OrganizationServiceProvider, Plan};
use serde_json::{Value, json};

laravel::db::migrations!(pub fn migrations = "examples/organization-demo/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_envs([
            ("APP_ENV", "local"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite:organization-demo.sqlite?mode=rwc"),
            // Every new user gets a personal organization...
            ("ORGANIZATION_PERSONAL", "true"),
            ("ORGANIZATION_INVITATION_URL", "/invitations/{token}"),
        ])
        .with_providers(|providers| {
            // Every organization is on the free plan: three members and one project...
            providers.add(
                OrganizationServiceProvider::<User>::new()
                    .plans([Plan::new("free").seats(3).max("projects", 1)]),
            );
        })
        .with_migrations(migrations())
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_routing(|routing, _| {
            routing.web(routes);
        })
}

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: u64, // as `laravel new` generates it
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl HasOrganizations for User {}

/// A note, which belongs to the organization it was written in.
#[belongs_to_organization]
#[model]
pub struct Note {
    pub id: i64,
    pub organization_id: i64,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

fn routes(route: &mut Router) {
    // JSON for curl, so the demo skips the CSRF check a browser form would pass...
    route
        .without_middleware::<PreventRequestForgery>()
        .group(|route| {
            route.post("/signup", signup);
            route.middleware(Authenticate).group(|route| {
                route.get("/organizations", organizations);
                route.post("/organizations", create_organization);
                route.post("/organizations/{organization}/switch", switch);
                route.post("/invitations/{token}", accept);
            });
            route
                .middleware((Authenticate, IdentifyOrganization))
                .group(|route| {
                    route.post("/projects", create_project);
                    route.post("/invite-links", invite_link);
                    route.get("/notes", notes);
                    route.post("/notes", create_note);
                });
        });
}

#[laravel::input]
#[validate(anyone)]
pub struct SignUp {
    #[validate(required)]
    pub name: String,
    #[validate(required, email)]
    pub email: String,
    #[validate(required, min_length(8))]
    pub password: String,
}

/// `POST /signup`: a new user, signed in, with their personal organization.
pub async fn signup(auth: Auth<User>, Valid(input): Valid<SignUp>) -> laravel::Result<Json<Value>> {
    let user = create!(User {
        name: input.name,
        email: input.email,
        password: input.password,
    })
    .await?;
    auth.login(&user).await?;
    let organizations = user.organizations().await?;
    Ok(Json(
        json!({ "user": user, "organizations": organizations }),
    ))
}

/// `GET /organizations`: the user's organizations.
pub async fn organizations(user: Authenticated<User>) -> laravel::Result<Json<Vec<Organization>>> {
    Ok(Json(user.organizations().await?))
}

#[laravel::input]
#[validate(anyone)]
pub struct Named {
    #[validate(required, max_length(255))]
    pub name: String,
}

/// `POST /organizations`: an organization the user owns.
pub async fn create_organization(
    user: Authenticated<User>,
    Valid(input): Valid<Named>,
) -> laravel::Result<Json<Organization>> {
    Ok(Json(
        create!(Organization {
            name: input.name,
            owner_id: user.user_id()
        })
        .await?,
    ))
}

/// `POST /organizations/{organization}/switch`: make it the user's current organization.
pub async fn switch(
    user: Authenticated<User>,
    organization: Organization,
) -> laravel::Result<Json<Value>> {
    user.switch_to(&organization).await?;
    Ok(Json(json!({ "current": organization.slug })))
}

/// `POST /projects`: a project in the current organization.
pub async fn create_project(
    user: Authenticated<User>,
    Current(organization): Current<Organization>,
    Valid(input): Valid<Named>,
) -> laravel::Result<Json<Project>> {
    user.authorize(OrganizationPolicy::create_project, &organization)
        .await?;
    Ok(Json(
        create!(organization.projects() { name: input.name }).await?,
    ))
}

/// `POST /invite-links`: a link to join the current organization as a member.
pub async fn invite_link(
    user: Authenticated<User>,
    Current(organization): Current<Organization>,
) -> laravel::Result<Json<Value>> {
    user.authorize(OrganizationPolicy::invite, &organization)
        .await?;
    let link = organization
        .invite_link()
        .as_role(Role::Member)
        .invited_by(&*user)
        .create()
        .await?;
    Ok(Json(
        json!({ "url": link.url(), "token": link.plain_text_token }),
    ))
}

/// `POST /invitations/{token}`: accept an invitation.
pub async fn accept(
    user: Authenticated<User>,
    Params(token): Params<String>,
) -> laravel::Result<Json<Value>> {
    let invitation = Invitation::find_by_token_or_fail(&token).await?;
    let member = invitation.accept(&*user).await?;
    Ok(Json(
        json!({ "joined": invitation.organization_id, "role": member.role }),
    ))
}

/// `GET /notes`: the current organization's notes, and nobody else's.
pub async fn notes() -> laravel::Result<Json<Vec<Note>>> {
    Ok(Json(Note::scoped().order_by(Note::id).get().await?))
}

/// A note's text is unique within its organization, and only there.
#[laravel::input]
#[validate(anyone)]
pub struct NewNote {
    #[validate(required, unique(Note::body, filter = Note::tenant_scope()))]
    pub body: String,
}

/// `POST /notes`: a note in the current organization.
pub async fn create_note(Valid(input): Valid<NewNote>) -> laravel::Result<Json<Note>> {
    Ok(Json(create!(Note { body: input.body }).await?))
}
