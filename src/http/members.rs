use std::any::{TypeId, type_name};
use std::marker::PhantomData;

use futures_util::future::BoxFuture;
use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::container::Registrar;
use laravel::crypt::Encrypter;
use laravel::db::{Builder, col};
use laravel::hash::Password;
use laravel::http::{Method, Middleware, Next, Redirect, Request, Response, StatusCode};
use laravel::model::Model;
use laravel::session::Session;
use laravel::validation::InvalidInput;
use laravel_core::crypt::hmac;
use serde::{Deserialize, Serialize};

use crate::http::current;
use crate::http::middleware::scope_session;
use crate::scoping::scope::ScopedTable;
use crate::service_provider::tenancy;
use crate::{Error, Organization};

/// The members guard [`members`](crate::OrganizationServiceProvider::members) registers: the
/// member model's type, and the framework's `Authenticate` with the guard for it.
#[derive(Clone, Copy)]
pub(crate) struct Registered {
    model: TypeId,
    name: &'static str,
    table: &'static str,
    authenticate: fn(Request, Next) -> BoxFuture<'static, laravel::Result<Response>>,
    /// Registers the guard in the container, which `Authenticate` resolves it from.
    pub(crate) register: fn(&mut Registrar),
}

impl Registered {
    pub(crate) fn of<M: Model + Authenticatable<Id = <M as Model>::Key>>() -> Self {
        Self {
            model: TypeId::of::<M>(),
            name: type_name::<M>(),
            table: M::META.table,
            authenticate: |request, next| {
                Box::pin(async move {
                    Authenticate::via::<MemberGuard<M>>()
                        .handle(request, next)
                        .await
                })
            },
            register: |app| {
                app.instance(MemberGuard::<M>::new());
            },
        }
    }
}

/// Refuses a member model that a shared database keeps in one table for every organization,
/// which would sign a member in to each of them.
pub(crate) fn check(registered: &Registered) -> Result<(), String> {
    if scoped(registered.table).is_some() {
        return Ok(());
    }
    Err(format!(
        "`{}` keeps every organization's members in one table: in a shared database, mark it `#[belongs_to_organization]` with an `organization_id` column, or give each organization its database with `DatabasePerOrganization`",
        registered.name
    ))
}

/// The scoped model's table named `table`, if one has it.
fn scoped(table: &str) -> Option<&'static ScopedTable> {
    inventory::iter::<ScopedTable>
        .into_iter()
        .find(|scoped| scoped.table == table)
}

/// The guard that reads the member the session keeps for the current organization.
struct MemberGuard<M>(PhantomData<fn() -> M>);

impl<M> MemberGuard<M> {
    const fn new() -> Self {
        Self(PhantomData)
    }
}

/// What the session keeps of a signed-in member, under the organization's key.
#[derive(Serialize, Deserialize)]
struct SignedIn<Id> {
    id: Id,
    /// A keyed hash of the member's table, organization and password hash, so a new password
    /// signs the member out everywhere else, as the framework's session guard does.
    fingerprint: String,
}

/// The session key of the member signed in to `organization`.
fn key(organization: &Organization) -> String {
    format!("laravel_organization.members.{}", organization.id)
}

/// What a member's fingerprint signs.
fn signed<M: Model + Authenticatable>(organization: &Organization, member: &M) -> Vec<u8> {
    let hash = member.auth_password().map_or("", |hash| hash.as_str());
    [M::META.table, &organization.id.to_string(), hash]
        .join("\0")
        .into_bytes()
}

/// A query of `M`'s rows in the current organization: all of them in its own database, and its
/// own in a shared one, when `M` is scoped.
fn in_organization<M: Model>() -> Builder<M> {
    let query = laravel::model::__query::<M>();
    let Some(scoped) = scoped(M::META.table) else {
        return query;
    };
    let column = col(format!("{}.{}", scoped.table, scoped.column));
    query.filter(match scoped.level.current() {
        Some(id) => column.eq(id),
        // Matches no row, and the guard turns it into `NoCurrentOrganization`...
        None => column.is_null(),
    })
}

impl<M: Model + Authenticatable<Id = <M as Model>::Key>> RequestGuard for MemberGuard<M> {
    type User = M;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<M>> {
        let Some(organization) = current::organization() else {
            return Ok(None);
        };
        let session = request.session()?;
        let Some(signed_in) = session.get::<SignedIn<M::Key>>(&key(&organization)) else {
            return Ok(None);
        };
        let member = in_organization::<M>().find(signed_in.id).await?;
        let encrypter = request.encrypter()?;
        let member = member.filter(|member| {
            let signed = signed(&organization, member);
            encrypter
                .keys()
                .any(|key| hmac::verify(key, [&signed], &signed_in.fingerprint))
        });
        if member.is_none() {
            session.forget(&key(&organization));
        }
        Ok(member)
    }
}

/// Signs members kept in each organization's database in and out of the current organization, as
/// `Auth` does the application's users, as a handler argument. Register the member model with
/// [`members`](crate::OrganizationServiceProvider::members), and put
/// [`AuthenticateMember`](struct@AuthenticateMember) on the members' routes:
///
/// ```no_run
/// use laravel::hash::Password;
/// use laravel::http::Redirect;
/// use laravel::validation::Valid;
/// use laravel_organization::MemberAuth;
/// # use laravel::model::model;
/// # #[laravel_organization::in_organization_database]
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct Member { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
///
/// #[laravel::input]
/// #[validate(anyone)]
/// pub struct MemberLogin {
///     #[validate(required, email)]
///     email: String,
///     #[validate(required)]
///     password: Password,
/// }
///
/// pub async fn login(auth: MemberAuth<Member>, Valid(form): Valid<MemberLogin>) -> laravel::Result<Redirect> {
///     auth.attempt(&form.email, &form.password).await?;
///     Ok(Redirect::to("/"))
/// }
///
/// pub async fn logout(auth: MemberAuth<Member>) -> laravel::Result<Redirect> {
///     auth.logout()?;
///     Ok(Redirect::to("/login"))
/// }
/// ```
///
/// The session keeps the member's key for the organization they signed in to alone, and is bound
/// to that organization, as [`ScopeSession`](crate::ScopeSession) binds it.
///
/// # Errors
///
/// A server error when [`members`](crate::OrganizationServiceProvider::members) registered another
/// model, or none, and the framework's `500` on a route without a session.
pub struct MemberAuth<M> {
    session: Session,
    encrypter: Encrypter,
    member: PhantomData<fn() -> M>,
}

impl<S: Send + Sync, M: Model + Authenticatable<Id = <M as Model>::Key>> FromRequestParts<S>
    for MemberAuth<M>
{
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> laravel::Result<Self> {
        let registered = registered().await?;
        if registered.model != TypeId::of::<M>() {
            return Err(laravel::Error::msg(format!(
                "`MemberAuth<{}>` signs in another model than the provider's `.members::<{}>()`: use one model for both",
                type_name::<M>(),
                registered.name,
            )));
        }
        Ok(Self {
            session: Session::from_request_parts(parts, state).await?,
            encrypter: laravel_core::crypt::of_request(&parts.extensions)?,
            member: PhantomData,
        })
    }
}

impl<M: Model + Authenticatable<Id = <M as Model>::Key>> MemberAuth<M> {
    /// Signs `member` in to the current organization, as after SSO checked who they are. The
    /// session gets a new ID, which prevents session fixation, and is bound to the organization.
    /// `member` is one read in this organization, as through [`attempt`](Self::attempt).
    ///
    /// # Errors
    ///
    /// [`SessionOfAnotherOrganization`](Error::SessionOfAnotherOrganization), a `403`, for a session
    /// bound to another organization, [`NoCurrentOrganization`](Error::NoCurrentOrganization)
    /// without [`IdentifyOrganization::guests()`](crate::IdentifyOrganization::guests) on the route,
    /// and the session's error when it can't be regenerated.
    pub fn login(&self, member: &M) -> laravel::Result<()> {
        let organization = current::organization().ok_or(Error::NoCurrentOrganization)?;
        scope_session(&self.session, &organization, true)?;
        self.session.regenerate()?;
        let fingerprint = hmac::sign(self.encrypter.key(), [signed(&organization, member)]);
        let signed_in = SignedIn {
            id: member.auth_id(),
            fingerprint,
        };
        self.session.put(&key(&organization), signed_in);
        Ok(())
    }

    /// Finds the member who logs in as `login`, such as by their email address, in the current
    /// organization, checks their password, and signs them in, as [`login`](Self::login) does. A
    /// failed attempt takes as long whether or not the member exists. Unlike `Auth`'s `attempt`,
    /// it doesn't throttle logins: put a `Throttle` middleware on the login route.
    ///
    /// # Errors
    ///
    /// A validation error, "These credentials do not match our records.", on the member's login
    /// field, such as `email`, when no member matches: a browser goes back to the form, and a JSON
    /// client gets a `422`. And [`login`](Self::login)'s.
    pub async fn attempt(&self, login: &str, password: &Password) -> laravel::Result<M> {
        current::organization().ok_or(Error::NoCurrentOrganization)?;
        let column = M::META
            .columns
            .iter()
            .find(|column| column.field == M::LOGIN_FIELD)
            .ok_or_else(|| {
                laravel::Error::msg(format!(
                    "`{}` has no `{}` column to log in by",
                    M::META.name,
                    M::LOGIN_FIELD
                ))
            })?;
        let member = in_organization::<M>()
            .filter(col(format!("{}.{}", M::META.table, column.name)).eq(login.to_owned()))
            .first()
            .await?;
        // Checked whether or not the member exists, so a missing one takes as long...
        let hash = member.as_ref().and_then(M::auth_password);
        let valid = laravel_core::hash::check_login(password.as_str(), hash).await;
        match member {
            Some(member) if valid => {
                self.login(&member)?;
                Ok(member)
            }
            _ => {
                let failed = laravel::lang::get!("These credentials do not match our records.");
                Err(InvalidInput::new().with(M::LOGIN_FIELD, failed).into())
            }
        }
    }

    /// Signs the member out: the session's data goes, the organization it was bound to with it,
    /// and the session gets a new ID and CSRF token. Keep the sign-out route out of
    /// [`AuthenticateMember`](struct@AuthenticateMember), so a session refused there can end.
    ///
    /// # Errors
    ///
    /// The session's error when it can't be invalidated.
    pub fn logout(&self) -> laravel::Result<()> {
        self.session.invalidate()
    }
}

async fn registered() -> laravel::Result<Registered> {
    let tenancy = tenancy().await?;
    let registered = tenancy.members.as_ref().ok_or_else(|| {
        laravel::Error::msg(
            "No member model is registered: add `.members::<Member>()` to the `OrganizationServiceProvider`",
        )
    })?;
    Ok(*registered)
}

/// Lets through only members signed in to the current organization with
/// [`MemberAuth`](MemberAuth), as `Authenticate` does the application's users, and refuses a
/// session that signed in to another, as [`ScopeSession`](crate::ScopeSession) does. A browser guest
/// goes to the organization's own login page, `/login` on its host, not the application's, and
/// back to the page after signing in, with `Redirect::intended`; a JSON client gets a `401`. Put
/// it after [`IdentifyOrganization::guests()`](crate::IdentifyOrganization::guests):
///
/// ```no_run
/// use laravel::routing::Router;
/// use laravel_organization::{AuthenticateMember, IdentifyOrganization};
///
/// # async fn login_form() {}
/// # async fn login() {}
/// # async fn logout() {}
/// # async fn dashboard() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware(IdentifyOrganization::guests()).group(|route| {
///         route.get("/login", login_form);
///         route.post("/login", login);
///         route.post("/logout", logout);
///         route.middleware(AuthenticateMember).group(|route| {
///             route.get("/", dashboard);
///         });
///     });
/// }
/// ```
///
/// On routes the `path` resolver names, as `/o/{organization}/..`, send guests to the
/// organization's login with [`redirect_guests_to`](Self::redirect_guests_to).
///
/// # Errors
///
/// [`SessionOfAnotherOrganization`](Error::SessionOfAnotherOrganization), a `403`, for a session
/// bound to another organization, [`NoCurrentOrganization`](Error::NoCurrentOrganization) without
/// `IdentifyOrganization::guests()` before it, and a server error without
/// [`members`](crate::OrganizationServiceProvider::members).
#[derive(Clone, Copy, Debug)]
pub struct AuthenticateMember {
    login: &'static str,
}

/// The middleware for routes of members kept in each organization's database; see
/// [`AuthenticateMember`](struct@AuthenticateMember).
// A value of the same name, so `AuthenticateMember` alone is the middleware, as `IdentifyOrganization` is...
#[allow(non_upper_case_globals)]
pub const AuthenticateMember: AuthenticateMember = AuthenticateMember { login: "/login" };

impl AuthenticateMember {
    /// Sends browser guests to `path` on the organization's host instead of `/login`, with
    /// `{organization}` in it the organization's slug:
    ///
    /// ```no_run
    /// use laravel_organization::AuthenticateMember;
    ///
    /// let members = AuthenticateMember::redirect_guests_to("/o/{organization}/login");
    /// ```
    #[must_use]
    pub const fn redirect_guests_to(path: &'static str) -> Self {
        Self { login: path }
    }
}

impl Middleware for AuthenticateMember {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let organization = current::organization().ok_or(Error::NoCurrentOrganization)?;
        let session = request.session()?.clone();
        scope_session(&session, &organization, false)?;
        let authenticate = registered().await?.authenticate;
        let browser = !request.expects_json();
        let intended = (*request.method() == Method::GET).then(|| request.full_url());
        match authenticate(request, next).await {
            // A guest, whom the framework would send to the application's login page...
            Err(error) if error.status() == StatusCode::UNAUTHORIZED && browser => {
                if let Some(intended) = intended {
                    session.put("url.intended", intended);
                }
                let login = self.login.replace("{organization}", &organization.slug);
                Ok(Response::new(Redirect::to(laravel::url::to(&login))))
            }
            answer => answer,
        }
    }
}
