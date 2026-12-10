use laravel::model::Model;

use crate::models::membership::{self, Members};
use crate::{HasOrganizations, Member, Role};

/// A level of the tenancy whose members have roles: [`Organization`](crate::Organization),
/// [`Project`](crate::Project), or a level of the application's own.
///
/// A member's role in a level is the override set there, else the nearest level above's, else
/// their organization role. To add a level below projects, such as environments, give its model
/// the tenant columns (`organization_id`, `project_id`, `owner_id`, `name`, `slug`, `settings`,
/// soft deletes and timestamps) and implement this trait:
///
/// ```no_run
/// use laravel::model::model;
/// use laravel::time::Timestamp;
/// use laravel_organization::{Organization, Project, Tenant};
///
/// #[model]
/// pub struct Environment {
///     pub id: i64,
///     pub organization_id: i64,
///     pub project_id: i64,
///     pub owner_id: i64,
///     pub name: String,
///     pub slug: String,
///     pub settings: serde_json::Value,
///     pub deleted_at: Option<Timestamp>,
///     pub created_at: Timestamp,
///     pub updated_at: Timestamp,
/// }
///
/// impl Tenant for Environment {
///     const LEVEL: &'static str = "environment";
///
///     fn organization_id(&self) -> i64 {
///         self.organization_id
///     }
///
///     fn owner_id(&self) -> i64 {
///         self.owner_id
///     }
///
///     fn parents(&self) -> Vec<(&'static str, i64)> {
///         vec![(Project::LEVEL, self.project_id), (Organization::LEVEL, self.organization_id)]
///     }
/// }
/// ```
pub trait Tenant: Model<Key = i64> {
    /// The level's name, which memberships store: `organization`, `project`, or your own.
    const LEVEL: &'static str;

    /// The organization this is, or belongs to.
    fn organization_id(&self) -> i64;

    /// The owner's user key, who is an owner here.
    fn owner_id(&self) -> i64;

    /// The levels above this one, nearest first and the organization last. An organization has
    /// none.
    fn parents(&self) -> Vec<(&'static str, i64)>;

    #[doc(hidden)]
    fn __id(&self) -> i64 {
        *Self::META.key.get(self)
    }

    /// Everyone with a role here, the organization's owner first, with their role here. Await it
    /// for each [`Member`], or ask for their users too with
    /// [`with_users`](crate::Members::with_users).
    ///
    /// ```no_run
    /// use laravel_organization::Tenant;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// for member in acme.members().await? {
    ///     println!("{} is {}", member.user_id, member.role);
    /// }
    /// # Ok(()) }
    /// ```
    fn members(&self) -> Members<'_, Self> {
        Members(self)
    }

    /// In an organization, makes `user` a member with `role`, checked against the plan's seats.
    /// Below it, gives a member of the organization `role` here, in place of the one they'd
    /// inherit.
    ///
    /// ```no_run
    /// use laravel_organization::{HasOrganizations, Organization, Project, Role, Tenant};
    ///
    /// # async fn example<U: HasOrganizations>(acme: Organization, website: Project, dana: U) -> laravel::Result<()> {
    /// acme.add_member(&dana, Role::Member).await?;
    /// website.add_member(&dana, Role::Admin).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`AlreadyAMember`](crate::Error::AlreadyAMember),
    /// [`SeatLimitReached`](crate::Error::SeatLimitReached),
    /// [`NotInOrganization`](crate::Error::NotInOrganization) below the organization, and
    /// [`OwnerIsTransferred`](crate::Error::OwnerIsTransferred) for `Role::Owner`.
    fn add_member(
        &self,
        user: &impl HasOrganizations,
        role: impl Into<Role>,
    ) -> impl Future<Output = laravel::Result<Member>> + Send {
        membership::add(self, user.user_id(), role.into())
    }

    /// Changes a member's role here. Below the organization, it sets the override as
    /// [`add_member`](Self::add_member) does.
    ///
    /// ```no_run
    /// use laravel_organization::{HasOrganizations, Organization, Role, Tenant};
    ///
    /// # async fn example<U: HasOrganizations>(acme: Organization, dana: U) -> laravel::Result<()> {
    /// acme.update_role(&dana, Role::Admin).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`NotAMember`](crate::Error::NotAMember), and
    /// [`OwnerCannotChange`](crate::Error::OwnerCannotChange) for the owner.
    fn update_role(
        &self,
        user: &impl HasOrganizations,
        role: impl Into<Role>,
    ) -> impl Future<Output = laravel::Result<Member>> + Send {
        membership::update_role(self, user.user_id(), role.into())
    }

    /// In an organization, removes `user` and their roles in its projects. Below it, clears
    /// their override, so they have the role they inherit again.
    ///
    /// ```no_run
    /// use laravel_organization::{HasOrganizations, Organization, Tenant};
    ///
    /// # async fn example<U: HasOrganizations>(acme: Organization, dana: U) -> laravel::Result<()> {
    /// acme.remove_member(&dana).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`NotAMember`](crate::Error::NotAMember), and
    /// [`OwnerCannotChange`](crate::Error::OwnerCannotChange) for the owner.
    fn remove_member(
        &self,
        user: &impl HasOrganizations,
    ) -> impl Future<Output = laravel::Result<()>> + Send {
        membership::remove(self, user.user_id())
    }
}
