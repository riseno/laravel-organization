use crate::{HasOrganizations, Project, Role};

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
