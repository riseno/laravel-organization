use laravel::auth::{Auth, Authenticatable};
use laravel::http::Redirect;
use serde::{Deserialize, Serialize};

use crate::user::text_column;
use crate::{
    Error, HasOrganizations, ImpersonationStarted, ImpersonationStopped, Organization,
    OrganizationPolicy, central, http::middleware,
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
    /// they were, for [`leave_impersonation`](Self::leave_impersonation).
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
            .unwrap_or_else(|| member.__id().to_string());
        session.put(
            SESSION_KEY,
            Impersonation {
                impersonator_id: admin.__id(),
                user_id: member.__id(),
                user,
                organization_id: organization.id,
                organization: organization.name.clone(),
            },
        );
        self.login(member).await?;
        session.put(middleware::SESSION_KEY, organization.id);
        ImpersonationStarted {
            organization: organization.clone(),
            impersonator_id: admin.__id(),
            user_id: member.__id(),
        }
        .dispatch()
        .await
    }

    async fn leave_impersonation(&self) -> laravel::Result<()> {
        let session = middleware::session().ok_or(Error::NoSession)?;
        let impersonation = impersonation().ok_or(Error::NotImpersonating)?;
        // `HasOrganizations` users are models keyed by `i64`, so the admin is found by key...
        let admin = central(|| {
            laravel::model::__query::<U>()
                .filter(U::META.key.eq(impersonation.impersonator_id))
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
