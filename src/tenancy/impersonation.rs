use laravel::auth::{Auth, Authenticatable};
use laravel::http::{Middleware, Next, Redirect, Request, Response};
use serde::{Deserialize, Serialize};

use crate::user::{UserKey, text_column};
use crate::{
    Error, HasOrganizations, ImpersonationStarted, ImpersonationStopped, Organization,
    OrganizationPolicy, Role, central, http::middleware, models::membership,
};

/// The session key that keeps an impersonation.
const SESSION_KEY: &str = "laravel_organization.impersonation";

/// An impersonation in progress: an admin signed in as one of the organization's members. Views
/// get it as `impersonation` on `web` routes, and [`impersonation()`] returns it.
///
/// ```no_run
/// if let Some(impersonation) = laravel_organization::impersonation() {
///     println!("User {} is signed in as {}", impersonation.impersonator_id, impersonation.user);
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Impersonation {
    /// The admin's user key.
    pub impersonator_id: i64,
    /// The impersonated member's user key.
    pub user_id: i64,
    /// The member's name, else their email address, for the banner.
    pub user: String,
    /// The organization's key.
    pub organization_id: i64,
    /// The organization's name, for the banner.
    pub organization: String,
}

/// The impersonation in progress in this session, on a `web` route.
///
/// ```no_run
/// let impersonating = laravel_organization::impersonation().is_some();
/// ```
#[must_use]
pub fn impersonation() -> Option<Impersonation> {
    middleware::session()?.get(SESSION_KEY)
}

/// Whether `impersonator` may impersonate `member` in `organization`, as
/// [`OrganizationPolicy::impersonate`] decides.
pub(crate) async fn allows(
    organization: &Organization,
    impersonator: i64,
    member: i64,
) -> laravel::Result<bool> {
    if impersonator == member || organization.owner_id == member {
        return Ok(false);
    }
    let (Some(actor), Some(target)) = (
        membership::role_of(organization, impersonator).await?,
        membership::role_of(organization, member).await?,
    ) else {
        return Ok(false);
    };
    Ok(actor.is_at_least(Role::Admin) && actor.is_at_least(target) && actor != target)
}

/// Whether the session's impersonation, if there's one, may reach `organization`: only its own,
/// and only while its admin may still impersonate the member there. Signed in as a member, the
/// admin reaches nothing of the member's elsewhere.
pub(crate) async fn reaches(organization: &Organization) -> laravel::Result<bool> {
    let Some(impersonation) = impersonation() else {
        return Ok(true);
    };
    Ok(impersonation.organization_id == organization.id
        && allows(
            organization,
            impersonation.impersonator_id,
            impersonation.user_id,
        )
        .await?)
}

/// Refuses `organization` with [`Error::CannotImpersonate`] unless the session's impersonation
/// [`reaches`] it.
pub(crate) async fn check_reach(organization: &Organization) -> laravel::Result<()> {
    if !reaches(organization).await? {
        return Err(Error::CannotImpersonate {
            organization: organization.name.clone(),
        }
        .into());
    }
    Ok(())
}

/// Impersonation through the framework's [`Auth`], on `web` routes. The prelude imports it:
///
/// ```no_run
/// use laravel::auth::Auth;
/// use laravel::http::Redirect;
/// use laravel::routing::Params;
/// use laravel_organization::prelude::*;
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl HasOrganizations for User {}
///
/// // POST /members/{member}/impersonate, behind `IdentifyOrganization`
/// pub async fn impersonate(
///     auth: Auth<User>,
///     Current(organization): Current<Organization>,
///     Params(member): Params<i64>,
/// ) -> laravel::Result<Redirect> {
///     let member = User::find_or_fail(member).await?;
///     auth.impersonate(&organization, &member).await?;
///     Ok(Redirect::to("/dashboard"))
/// }
/// ```
///
/// Both ends are written to the [audit log](crate::Audit), and
/// [`leave_impersonation`] is a handler for the banner's form.
pub trait Impersonate<U> {
    /// Signs in as `member` of `organization`, which becomes the session's organization, if
    /// [`OrganizationPolicy::impersonate`] lets the signed-in user. The session remembers who
    /// they were, for [`leave_impersonation`](Self::leave_impersonation). The impersonation
    /// reaches that organization alone, while the policy still lets them, and
    /// [`ProtectFromImpersonation`] keeps it off the member's account routes.
    ///
    /// ```no_run
    /// # use laravel::auth::Auth;
    /// # use laravel_organization::prelude::*;
    /// # async fn example<U: HasOrganizations + laravel::auth::Authenticatable>(auth: Auth<U>, acme: Organization, dana: U) -> laravel::Result<()> {
    /// auth.impersonate(&acme, &dana).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Unauthenticated`] for a guest, [`Error::CannotImpersonate`] when the policy says
    /// no, [`Error::AlreadyImpersonating`] while an impersonation is in progress, and
    /// [`Error::NoSession`] off `web` routes.
    fn impersonate(
        &self,
        organization: &Organization,
        member: &U,
    ) -> impl Future<Output = laravel::Result<()>> + Send;

    /// Signs the impersonator back in.
    ///
    /// ```no_run
    /// # use laravel::auth::Auth;
    /// # use laravel_organization::prelude::*;
    /// # async fn example<U: HasOrganizations + laravel::auth::Authenticatable>(auth: Auth<U>) -> laravel::Result<()> {
    /// auth.leave_impersonation().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::NotImpersonating`] when there's no impersonation in progress.
    fn leave_impersonation(&self) -> impl Future<Output = laravel::Result<()>> + Send;
}

impl<U: HasOrganizations + Authenticatable> Impersonate<U> for Auth<U> {
    async fn impersonate(&self, organization: &Organization, member: &U) -> laravel::Result<()> {
        let admin = self.user().await?.ok_or(Error::Unauthenticated)?;
        let session = middleware::session().ok_or(Error::NoSession)?;
        if impersonation().is_some() {
            return Err(Error::AlreadyImpersonating.into());
        }
        if !OrganizationPolicy::impersonate(&admin, organization, member).await? {
            return Err(Error::CannotImpersonate {
                organization: organization.name.clone(),
            }
            .into());
        }
        let user = text_column(member, "name")
            .or_else(|| member.invitation_email())
            .unwrap_or_else(|| member.user_id().to_string());
        session.put(
            SESSION_KEY,
            Impersonation {
                impersonator_id: admin.user_id(),
                user_id: member.user_id(),
                user,
                organization_id: organization.id,
                organization: organization.name.clone(),
            },
        );
        self.login(member).await?;
        session.put(middleware::SESSION_KEY, organization.id);
        ImpersonationStarted {
            organization: organization.clone(),
            impersonator_id: admin.user_id(),
            user_id: member.user_id(),
        }
        .dispatch()
        .await
    }

    async fn leave_impersonation(&self) -> laravel::Result<()> {
        let session = middleware::session().ok_or(Error::NoSession)?;
        let impersonation = impersonation().ok_or(Error::NotImpersonating)?;
        let admin = central(|| {
            laravel::model::__query::<U>()
                .filter(
                    U::META
                        .key
                        .eq(U::Key::from_i64(impersonation.impersonator_id)),
                )
                .first()
        })
        .await?
        .ok_or(Error::NotImpersonating)?;
        session.forget(SESSION_KEY);
        self.login(&admin).await?;
        ImpersonationStopped {
            organization: central(|| Organization::find_or_fail(impersonation.organization_id))
                .await?,
            impersonator_id: impersonation.impersonator_id,
            user_id: impersonation.user_id,
        }
        .dispatch()
        .await
    }
}

/// A handler that ends the session's impersonation and goes back to `/`, which the
/// `organization::impersonation` banner's form posts to. Route it in the `web` group:
///
/// ```no_run
/// use laravel::routing::Router;
/// use laravel_organization::leave_impersonation;
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_organization::HasOrganizations for User {}
///
/// pub fn routes(route: &mut Router) {
///     route.post("/impersonation/leave", leave_impersonation::<User>);
/// }
/// ```
///
/// # Errors
///
/// [`Error::NotImpersonating`] when there's no impersonation in progress.
pub async fn leave_impersonation<U: HasOrganizations + Authenticatable>(
    auth: Auth<U>,
) -> laravel::Result<Redirect> {
    auth.leave_impersonation().await?;
    Ok(Redirect::to("/"))
}

/// Refuses its routes with a `403` while an admin is signed in as a member: the member's own
/// account, as their password, email address, two-factor settings, API tokens or account
/// deletion, which an impersonation must not change. [`IdentifyOrganization`] keeps an
/// impersonation to its organization; this keeps it off the rest. Put it on those routes, in the
/// `web` group:
///
/// ```no_run
/// use laravel::auth::Authenticate;
/// use laravel::routing::Router;
/// use laravel_organization::ProtectFromImpersonation;
///
/// # async fn update_password() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware((Authenticate, ProtectFromImpersonation)).group(|route| {
///         route.put("/user/password", update_password);
///     });
/// }
/// ```
///
/// [`IdentifyOrganization`]: struct@crate::IdentifyOrganization
///
/// # Errors
///
/// [`Error::ProtectedFromImpersonation`] while an impersonation is in progress.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProtectFromImpersonation;

impl Middleware for ProtectFromImpersonation {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let impersonating = request
            .session()
            .is_ok_and(|session| session.get::<Impersonation>(SESSION_KEY).is_some());
        if impersonating {
            return Err(Error::ProtectedFromImpersonation.into());
        }
        Ok(next.run(request).await)
    }
}
