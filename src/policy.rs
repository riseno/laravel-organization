use crate::{HasOrganizations, Organization, Project, Role};

/// Abilities on an organization by the default roles, for `user.can(..)` and
/// `user.authorize(..)`:
///
/// ```no_run
/// use laravel::auth::Authorizable;
/// use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
///
/// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
/// user.authorize(OrganizationPolicy::invite, &acme).await?;
/// # Ok(()) }
/// ```
///
/// | Ability | Who |
/// | --- | --- |
/// | `view` | Members |
/// | `update`, `invite`, `manage_members`, `create_project` | Admins and the owner |
/// | `delete`, `transfer_ownership` | The owner |
/// | `impersonate`, with the member | Admins and the owner, of members below them |
///
/// With roles of your own, write a policy that checks them with
/// [`has_role_in`](HasOrganizations::has_role_in).
#[derive(Clone, Copy, Debug)]
pub struct OrganizationPolicy;

impl OrganizationPolicy {
    /// Members may see the organization.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::view, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn view<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        user.is_member_of(organization).await
    }

    /// Admins may change its name and settings.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::update, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn update<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        user.has_role_in(organization, Role::Admin).await
    }

    /// The owner may delete it.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::delete, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn delete<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        Ok(user.owns(organization))
    }

    /// Admins may invite people.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::invite, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn invite<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        user.has_role_in(organization, Role::Admin).await
    }

    /// Admins may change and remove members.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::manage_members, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn manage_members<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        user.has_role_in(organization, Role::Admin).await
    }

    /// Admins may create projects.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::create_project, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn create_project<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        user.has_role_in(organization, Role::Admin).await
    }

    /// The owner may hand the organization to someone else.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::transfer_ownership, &acme).await?;
    /// # Ok(()) }
    /// ```
    pub async fn transfer_ownership<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
    ) -> laravel::Result<bool> {
        Ok(user.owns(organization))
    }

    /// Admins and the owner may [impersonate](crate::Impersonate::impersonate) a member whose
    /// role is below theirs: never the owner, nor themselves, nor someone outside the
    /// organization.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Organization, OrganizationPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, acme: Organization, dana: U) -> laravel::Result<()> {
    /// let allowed = user.can(OrganizationPolicy::impersonate, (&acme, &dana)).await?;
    /// # Ok(()) }
    /// ```
    pub async fn impersonate<U: HasOrganizations>(
        user: &U,
        organization: &Organization,
        member: &U,
    ) -> laravel::Result<bool> {
        if user.__id() == member.__id() || member.owns(organization) {
            return Ok(false);
        }
        let (Some(actor), Some(target)) = (
            user.role_in(organization).await?,
            member.role_in(organization).await?,
        ) else {
            return Ok(false);
        };
        Ok(actor.is_at_least(Role::Admin) && actor.is_at_least(target) && actor != target)
    }
}

/// Abilities on a project by the default roles, with the role a member has in the project:
/// its override, else their organization role.
///
/// ```no_run
/// use laravel::auth::Authorizable;
/// use laravel_organization::{HasOrganizations, Project, ProjectPolicy};
///
/// # async fn example<U: HasOrganizations + Authorizable>(user: U, website: Project) -> laravel::Result<()> {
/// let may_edit = user.can(ProjectPolicy::update, &website).await?;
/// # Ok(()) }
/// ```
///
/// | Ability | Who |
/// | --- | --- |
/// | `view` | Members |
/// | `update`, `delete`, `manage_members` | Admins and owners |
#[derive(Clone, Copy, Debug)]
pub struct ProjectPolicy;

impl ProjectPolicy {
    /// Members may see the project.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Project, ProjectPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, website: Project) -> laravel::Result<()> {
    /// let allowed = user.can(ProjectPolicy::view, &website).await?;
    /// # Ok(()) }
    /// ```
    pub async fn view<U: HasOrganizations>(user: &U, project: &Project) -> laravel::Result<bool> {
        user.is_member_of(project).await
    }

    /// Admins may change it.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Project, ProjectPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, website: Project) -> laravel::Result<()> {
    /// let allowed = user.can(ProjectPolicy::update, &website).await?;
    /// # Ok(()) }
    /// ```
    pub async fn update<U: HasOrganizations>(user: &U, project: &Project) -> laravel::Result<bool> {
        user.has_role_in(project, Role::Admin).await
    }

    /// Admins may delete it.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Project, ProjectPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, website: Project) -> laravel::Result<()> {
    /// let allowed = user.can(ProjectPolicy::delete, &website).await?;
    /// # Ok(()) }
    /// ```
    pub async fn delete<U: HasOrganizations>(user: &U, project: &Project) -> laravel::Result<bool> {
        user.has_role_in(project, Role::Admin).await
    }

    /// Admins may change members' roles in it.
    ///
    /// ```no_run
    /// # use laravel::auth::Authorizable;
    /// # use laravel_organization::{HasOrganizations, Project, ProjectPolicy};
    /// # async fn example<U: HasOrganizations + Authorizable>(user: U, website: Project) -> laravel::Result<()> {
    /// let allowed = user.can(ProjectPolicy::manage_members, &website).await?;
    /// # Ok(()) }
    /// ```
    pub async fn manage_members<U: HasOrganizations>(
        user: &U,
        project: &Project,
    ) -> laravel::Result<bool> {
        user.has_role_in(project, Role::Admin).await
    }
}
