use laravel::db::Value;
use laravel::model::Model;

use crate::{
    Error, Member, Organization, OrganizationSwitched, Role, Tenant, http::middleware,
    models::membership, tenancy::auto_join,
};

/// The model's text column named `column`, for code that only knows `M: Model`.
pub(crate) fn text_column<M: Model>(model: &M, column: &str) -> Option<String> {
    let field = M::META.columns.iter().find(|field| field.name == column)?;
    match (field.value)(model) {
        Value::Text(Some(text)) => Some(text.into_owned()),
        _ => None,
    }
}

/// The application's user, as a member of organizations. Implement it with an empty `impl`:
///
/// ```no_run
/// use laravel::auth::Authenticatable;
/// use laravel::model::model;
/// use laravel_organization::HasOrganizations;
///
/// #[model]
/// #[derive(Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     #[serde(skip)]
///     pub password: laravel::hash::PasswordHash,
///     #[serde(skip)]
///     pub remember_token: Option<laravel::auth::RememberToken>,
/// }
///
/// impl HasOrganizations for User {}
/// ```
pub trait HasOrganizations: Model<Key = i64> {
    /// The address an email invitation must have been sent to for this user to accept it: the
    /// `email` column. Override it when the address lives elsewhere.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # fn example<U: HasOrganizations>(user: U) {
    /// let email = user.invitation_email();
    /// # }
    /// ```
    fn invitation_email(&self) -> Option<String> {
        text_column(self, "email")
    }

    /// Whether the user's address is verified, which joining by email domain needs: the
    /// `email_verified_at` column of the framework's `MustVerifyEmail` is set. Override it when
    /// verification lives elsewhere.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # fn example<U: HasOrganizations>(user: U) {
    /// let may_join = user.email_verified();
    /// # }
    /// ```
    fn email_verified(&self) -> bool {
        Self::META
            .columns
            .iter()
            .find(|field| field.name == "email_verified_at")
            .is_some_and(|field| {
                matches!(
                    (field.value)(self),
                    Value::Timestamp(Some(_)) | Value::DateTime(Some(_))
                )
            })
    }

    #[doc(hidden)]
    fn __id(&self) -> i64 {
        *Self::META.key.get(self)
    }

    /// The organizations the user may [join](Self::join) by their verified address's domain.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # async fn example<U: HasOrganizations>(user: U) -> laravel::Result<()> {
    /// for organization in user.joinable_organizations().await? {
    ///     println!("Join {}", organization.name);
    /// }
    /// # Ok(()) }
    /// ```
    fn joinable_organizations(
        &self,
    ) -> impl Future<Output = laravel::Result<Vec<Organization>>> + Send {
        let domain = auto_join::verified_domain(self);
        let user = self.__id();
        async move {
            let Some(domain) = domain else {
                return Ok(Vec::new());
            };
            let Some((_, organization)) = auto_join::joinable(&domain).await? else {
                return Ok(Vec::new());
            };
            let member = membership::role_of(&organization, user).await?.is_some();
            Ok(if member {
                Vec::new()
            } else {
                vec![organization]
            })
        }
    }

    /// Joins `organization` by the domain of the user's verified address, with the role its
    /// [`auto_join`](Organization::auto_join) gives.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # async fn example<U: HasOrganizations>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let member = user.join(&acme).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::EmailNotVerified`], [`Error::CannotJoin`] when the organization doesn't take the
    /// address's domain, [`Error::AlreadyAMember`] and [`Error::SeatLimitReached`].
    fn join(
        &self,
        organization: &Organization,
    ) -> impl Future<Output = laravel::Result<Member>> + Send {
        auto_join::join(organization, self.__id(), auto_join::verified_domain(self))
    }

    /// The organizations the user owns or is a member of, oldest first, without trashed ones.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # async fn example<U: HasOrganizations>(user: U) -> laravel::Result<()> {
    /// for organization in user.organizations().await? {
    ///     println!("{}", organization.name);
    /// }
    /// # Ok(()) }
    /// ```
    fn organizations(&self) -> impl Future<Output = laravel::Result<Vec<Organization>>> + Send {
        membership::organizations_of(self.__id())
    }

    /// The user's role in an organization, a project or another level: the override set there,
    /// else the nearest level above's, else their organization role. `None` when they aren't a
    /// member.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Project, Role};
    /// # async fn example<U: HasOrganizations>(user: U, website: Project) -> laravel::Result<()> {
    /// if user.role_in(&website).await? == Some(Role::Admin) {
    ///     // ...
    /// }
    /// # Ok(()) }
    /// ```
    fn role_in<T: Tenant>(
        &self,
        tenant: &T,
    ) -> impl Future<Output = laravel::Result<Option<Role>>> + Send {
        membership::role_of(tenant, self.__id())
    }

    /// Whether the user's role there is `role` or ranks above it, as an owner does above an
    /// admin. Policies check abilities with it.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Project, Role};
    /// # async fn example<U: HasOrganizations>(user: U, website: Project) -> laravel::Result<()> {
    /// let can_manage = user.has_role_in(&website, Role::Admin).await?;
    /// # Ok(()) }
    /// ```
    fn has_role_in<T: Tenant>(
        &self,
        tenant: &T,
        role: impl Into<Role>,
    ) -> impl Future<Output = laravel::Result<bool>> + Send {
        let role = role.into();
        let user = self.__id();
        async move {
            let actual = membership::role_of(tenant, user).await?;
            Ok(actual.is_some_and(|actual| actual.is_at_least(role)))
        }
    }

    /// Whether the user has any role there.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # async fn example<U: HasOrganizations>(user: U, acme: Organization) -> laravel::Result<()> {
    /// assert!(user.is_member_of(&acme).await?);
    /// # Ok(()) }
    /// ```
    fn is_member_of<T: Tenant>(
        &self,
        tenant: &T,
    ) -> impl Future<Output = laravel::Result<bool>> + Send {
        let user = self.__id();
        async move { Ok(membership::role_of(tenant, user).await?.is_some()) }
    }

    /// Whether the user owns the organization.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # fn example<U: HasOrganizations>(user: U, acme: Organization) {
    /// assert!(user.owns(&acme));
    /// # }
    /// ```
    fn owns(&self, organization: &Organization) -> bool {
        organization.owner_id == self.__id()
    }

    /// Makes `organization` the user's current one, for this request and, through the session,
    /// the next ones that resolve it from the session.
    ///
    /// ```no_run
    /// use laravel::auth::Authenticated;
    /// use laravel::http::Redirect;
    /// use laravel_organization::{HasOrganizations, Organization};
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl HasOrganizations for User {}
    ///
    /// // POST /organizations/{organization}/switch
    /// pub async fn switch(user: Authenticated<User>, organization: Organization) -> laravel::Result<Redirect> {
    ///     user.switch_to(&organization).await?;
    ///     Ok(Redirect::to("/dashboard"))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// [`NotAMember`](Error::NotAMember), [`CannotImpersonate`](Error::CannotImpersonate) while
    /// impersonating in another organization, and [`NoSession`](Error::NoSession) on a route
    /// without a session.
    fn switch_to(
        &self,
        organization: &Organization,
    ) -> impl Future<Output = laravel::Result<()>> + Send {
        let user = self.__id();
        async move {
            if organization.trashed() || membership::role_of(organization, user).await?.is_none() {
                return Err(Error::NotAMember {
                    organization: organization.name.clone(),
                }
                .into());
            }
            crate::tenancy::impersonation::check_reach(organization).await?;
            let session = middleware::session().ok_or(Error::NoSession)?;
            session.put(middleware::SESSION_KEY, organization.id);
            organization.make_current();
            OrganizationSwitched {
                organization: organization.clone(),
                user_id: user,
            }
            .dispatch()
            .await
        }
    }
}
