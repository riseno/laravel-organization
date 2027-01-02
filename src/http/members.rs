use std::any::{TypeId, type_name};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::net::IpAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_util::future::BoxFuture;
use laravel::auth::events::LoginThrottled;
use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::container::Registrar;
use laravel::crypt::Encrypter;
use laravel::db::{Builder, col};
use laravel::hash::Password;
use laravel::http::{Method, Middleware, Next, Redirect, Request, Response, StatusCode};
use laravel::model::Model;
use laravel::rate_limit::{self, Limit};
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

/// The [`RequestGuard`] that authenticates an organization's members, for code that takes a
/// guard: the framework's `Authenticate::via`, or an admin panel's, as Halogen's `Panel::guard`.
/// [`members`](crate::OrganizationServiceProvider::members) registers it in the container:
///
/// ```no_run
/// use laravel::auth::Authenticate;
/// use laravel::routing::Router;
/// use laravel_organization::{IdentifyOrganization, MemberGuard};
/// # use laravel::model::model;
/// # #[laravel_organization::in_organization_database]
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct Member { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
///
/// # async fn dashboard() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware(IdentifyOrganization::guests()).group(|route| {
///         route.get("/", dashboard).middleware(Authenticate::via::<MemberGuard<Member>>());
///     });
/// }
/// ```
///
/// Its user is the member [`MemberAuth`] signed in to the current organization, and nobody when no
/// organization is current, so make one current before it runs. On your own routes prefer
/// [`AuthenticateMember`](struct@AuthenticateMember), which also refuses a session signed in to
/// another organization with a `403`, and sends guests to the organization's login page.
pub struct MemberGuard<M>(PhantomData<fn() -> M>);

impl<M> MemberGuard<M> {
    /// The guard for the member model `M`, the one given to
    /// [`members`](crate::OrganizationServiceProvider::members).
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<M> Default for MemberGuard<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> fmt::Debug for MemberGuard<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemberGuard").finish()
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
    /// The client's address, and its IPv4 address or IPv6 `/64` network, which logins are
    /// throttled by.
    ip: IpAddr,
    network: String,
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
        let request = Request::from_http(laravel::axum::http::Request::from_parts(
            parts.clone(),
            Body::empty(),
        ));
        Ok(Self {
            ip: request.ip(),
            network: request.ip_network(),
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
    /// failed attempt takes as long whether or not the member exists.
    ///
    /// Attempts are throttled as `Auth`'s `attempt` throttles them: five a minute for the login,
    /// whatever its case, accents, whitespace and invisible characters, from the client's network,
    /// counted before the password is checked and cleared when it matches. Each organization
    /// counts its own, apart from the others' and from `Auth`'s. The limit is for one login: to
    /// limit one address across all logins too, keep a `Throttle` middleware on the route, as
    /// `Throttle::per_minute(30)`. Change the limit with
    /// [`throttle`](PendingMemberAttempt::throttle):
    ///
    /// ```no_run
    /// use laravel::rate_limit::Limit;
    /// # use laravel::model::model;
    /// # #[laravel_organization::in_organization_database]
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct Member { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    ///
    /// # async fn example(auth: laravel_organization::MemberAuth<Member>, password: laravel::hash::Password) -> laravel::Result<()> {
    /// auth.attempt("dana@acme.test", &password)
    ///     .throttle(Limit::per_minute(3))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// A validation error, "These credentials do not match our records.", on the member's login
    /// field, such as `email`, when no member matches: a browser goes back to the form, and a JSON
    /// client gets a `422`. Past the limit, the framework's "Too many login attempts." on the same
    /// field with a `429`, after its [`LoginThrottled`] event. And [`login`](Self::login)'s, and
    /// the cache store's.
    ///
    /// With row-level security, a failed or refused attempt in a request
    /// [commits](crate::rls::commit_even_on_error) the request's transaction, throttled or not, so
    /// the counts and a `LoginThrottled` listener's writes stand. That doesn't reach into an
    /// `organization.execute(..)` or a `db::transaction` around the attempt, which its error rolls
    /// back: with a `database` cache store, the failure isn't counted. On a central login page,
    /// use [`IdentifyOrganization::guests()`](crate::IdentifyOrganization::guests) instead, or
    /// keep the cache on Redis.
    pub fn attempt<'a>(
        &'a self,
        login: &'a str,
        password: &'a Password,
    ) -> PendingMemberAttempt<'a, M> {
        PendingMemberAttempt {
            auth: self,
            login,
            password,
            limit: Some(Limit::per_minute(5)),
            future: None,
        }
    }

    /// Counts an attempt to log in to `organization` as `login` against `limit`, and returns the
    /// key to clear when it succeeds. The framework's `login:` key, with the organization in it.
    async fn count_attempt(
        &self,
        organization: &Organization,
        login: &str,
        limit: Limit,
    ) -> laravel::Result<String> {
        let key = format!(
            "laravel_organization:login:{}:{limit:?}:{}|{}",
            organization.id,
            throttled_login(login),
            self.network
        );
        let Err(too_many) = rate_limit::attempt(&key, limit).await? else {
            return Ok(key);
        };
        // The refusal would roll back a listener's writes, and a route `Throttle`'s hit...
        crate::rls::commit_even_on_error();
        let retry_after = too_many.retry_after();
        let event = LoginThrottled {
            login: login.to_owned(),
            ip: self.ip,
            retry_after,
        };
        // Reported, as the framework's own are, so a failing listener keeps the refusal...
        if let Err(error) = laravel::event::dispatch(event).await {
            tracing::error!(target: "laravel_organization", %error, "a `LoginThrottled` listener failed");
        }
        let seconds = u64::try_from(retry_after.as_nanos().div_ceil(1_000_000_000))
            .unwrap_or(u64::MAX)
            .max(1);
        let message = laravel::lang::choice!(
            seconds,
            "Too many login attempts. Please try again in :seconds second.",
            "Too many login attempts. Please try again in :seconds seconds.",
            seconds = seconds,
        );
        Err(laravel::Error::new(
            429,
            InvalidInput::new().with(M::LOGIN_FIELD, message),
        ))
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

/// A member's login attempt, which [`MemberAuth::attempt`] returns: a future that checks the
/// password and signs the member in.
#[must_use = "a login attempt does nothing unless awaited"]
pub struct PendingMemberAttempt<'a, M> {
    auth: &'a MemberAuth<M>,
    login: &'a str,
    password: &'a Password,
    /// `None` without throttling.
    limit: Option<Limit>,
    /// The attempt, made at the first poll.
    future: Option<BoxFuture<'a, laravel::Result<M>>>,
}

impl<M> fmt::Debug for PendingMemberAttempt<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingMemberAttempt")
            .field("login", &self.login)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl<M> PendingMemberAttempt<'_, M> {
    /// Allows `limit` attempts instead of five a minute, as `Auth`'s `throttle` does. Different
    /// limits count attempts separately.
    pub fn throttle(mut self, limit: Limit) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Checks the password without counting the attempt, for a route that limits each login
    /// itself. A `Throttle` middleware limits an address, not a login: guesses at one member's
    /// password from many addresses aren't counted together.
    pub fn without_throttling(mut self) -> Self {
        self.limit = None;
        self
    }
}

impl<'a, M: Model + Authenticatable<Id = <M as Model>::Key>> PendingMemberAttempt<'a, M> {
    async fn run(
        auth: &'a MemberAuth<M>,
        login: &'a str,
        password: &'a Password,
        limit: Option<Limit>,
    ) -> laravel::Result<M> {
        let organization = current::organization().ok_or(Error::NoCurrentOrganization)?;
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
        let key = match limit {
            Some(limit) => Some(auth.count_attempt(&organization, login, limit).await?),
            None => None,
        };
        let member = in_organization::<M>()
            .filter(col(format!("{}.{}", M::META.table, column.name)).eq(login.to_owned()))
            .first()
            .await?;
        // Checked whether or not the member exists, so a missing one takes as long...
        let hash = member.as_ref().and_then(M::auth_password);
        let valid = laravel_core::hash::check_login(password.as_str(), hash).await;
        match member {
            Some(member) if valid => {
                if let Some(key) = key {
                    rate_limit::clear(&key).await?;
                }
                auth.login(&member)?;
                Ok(member)
            }
            _ => {
                // The `database` cache store counts in the request's transaction, which the
                // refusal would roll back: this attempt's count, or a route `Throttle`'s...
                crate::rls::commit_even_on_error();
                let failed = laravel::lang::get!("These credentials do not match our records.");
                Err(InvalidInput::new().with(M::LOGIN_FIELD, failed).into())
            }
        }
    }
}

impl<M: Model + Authenticatable<Id = <M as Model>::Key>> Future for PendingMemberAttempt<'_, M> {
    type Output = laravel::Result<M>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        this.future
            .get_or_insert_with(|| {
                Box::pin(Self::run(this.auth, this.login, this.password, this.limit))
            })
            .as_mut()
            .poll(context)
    }
}

/// `login` as the limiter counts it: the framework's trimmed, transliterated and lowercased key,
/// without whitespace anywhere, control characters, or characters that show nothing. MySQL's
/// comparison ignores those, so each variant would find the member with a count of its own.
fn throttled_login(login: &str) -> String {
    let visible: String = login
        .chars()
        .filter(|&character| !invisible(character))
        .collect();
    deunicode::deunicode_with_tofu(&visible, "")
        .split_whitespace()
        .collect::<String>()
        .to_lowercase()
}

/// Whitespace, controls, and Unicode's default ignorable and interlinear annotation characters.
fn invisible(character: char) -> bool {
    character.is_whitespace()
        || character.is_control()
        || matches!(
            character,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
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

#[cfg(test)]
mod tests {
    use super::throttled_login;

    #[test]
    fn what_shows_nothing_is_not_a_login_of_its_own() {
        for login in [
            " DANA@Example.test ",
            "da na@example.test\n",
            "da\u{1}na@example.test",
            "da\u{a0}na@example.test",
            "da\u{3000}na@example.test",
            "da\u{200b}na@ex\u{e0001}ample.test\u{feff}",
            "d\u{e4}na@example.test",
            "da\u{308}na@example.test",
        ] {
            assert_eq!(throttled_login(login), "dana@example.test", "{login:?}");
        }
        assert_ne!(throttled_login("dan@example.test"), "dana@example.test");
    }
}
