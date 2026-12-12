use std::any::Any;
use std::collections::HashMap;
use std::ops::Deref;

use futures_util::future::BoxFuture;

use laravel::model::{create, model, row, update};
use laravel::time::Timestamp;
use serde::Serialize;

use crate::user::UserKey;
use crate::{
    Error, HasOrganizations, MemberJoined, MemberRemoved, Organization, Role, RoleChanged, Tenant,
    central, service_provider,
};

/// A member's role at one level. The organization's row makes them a member, and a lower
/// level's row overrides their role there. The owner has no row: `owner_id` makes them one.
#[model]
pub(crate) struct Membership {
    pub(crate) id: i64,
    pub(crate) organization_id: i64,
    pub(crate) user_id: i64,
    pub(crate) level: String,
    pub(crate) tenant_id: i64,
    pub(crate) role: Role,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
}

impl Membership {
    /// The user's row at one level of the organization.
    pub(crate) async fn of(
        organization_id: i64,
        user_id: i64,
        level: &str,
        tenant_id: i64,
    ) -> laravel::Result<Option<Self>> {
        central(|| {
            Self::query()
                .filter(
                    Self::organization_id.eq(organization_id)
                        & Self::user_id.eq(user_id)
                        & Self::level.eq(level)
                        & Self::tenant_id.eq(tenant_id),
                )
                .first()
        })
        .await
    }
}

/// A member of an organization or a project, with the role they have there.
///
/// ```no_run
/// use laravel_organization::{Role, Tenant};
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let admins = acme
///     .members()
///     .await?
///     .into_iter()
///     .filter(|member| member.role == Role::Admin);
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Member {
    /// The user's key.
    pub user_id: i64,
    /// Their role here.
    pub role: Role,
    /// Whether the role comes from a level above, as an organization role does in a project
    /// without an override.
    pub inherited: bool,
    /// When they joined the organization.
    pub joined_at: Timestamp,
}

/// The members of an organization or a project, which [`Tenant::members`] returns. Await it for
/// each [`Member`], or ask for their users too with [`with_users`](Self::with_users).
#[must_use = "await the members, or ask for `with_users()` first"]
pub struct Members<'a, T>(pub(crate) &'a T);

impl<'a, T: Tenant> IntoFuture for Members<'a, T> {
    type Output = laravel::Result<Vec<Member>>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(members(self.0))
    }
}

impl<T: Tenant> Members<'_, T> {
    /// Each member with their user, in the same order, as Jetstream's `$team->users` gives them.
    /// A member whose user row is gone is left out.
    ///
    /// ```no_run
    /// use laravel_organization::Tenant;
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub name: String, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// for member in acme.members().with_users::<User>().await? {
    ///     println!("{} is {}", member.user.name, member.role);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn with_users<U: HasOrganizations>(self) -> laravel::Result<Vec<MemberWithUser<U>>> {
        let members = members(self.0).await?;
        let mut users: HashMap<i64, U> = HashMap::new();
        // A read per 10,000, below what a statement binds on every database...
        for chunk in members.chunks(10_000) {
            let keys: Vec<U::Key> = chunk
                .iter()
                .map(|member| U::Key::from_i64(member.user_id))
                .collect();
            let found = central(|| {
                laravel::model::__query::<U>()
                    .filter(U::META.key.is_in(keys))
                    .get()
            })
            .await?;
            users.extend(found.into_iter().map(|user| (user.user_id(), user)));
        }
        Ok(members
            .into_iter()
            .filter_map(|member| {
                let user = users.remove(&member.user_id)?;
                Some(MemberWithUser { user, member })
            })
            .collect())
    }
}

/// A [`Member`] with their user, which [`Members::with_users`] lists. It dereferences to the
/// member, so `member.role` reads as on a [`Member`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MemberWithUser<U> {
    /// The user.
    pub user: U,
    /// Their membership: their key, role, whether it's inherited, and when they joined.
    #[serde(flatten)]
    pub member: Member,
}

impl<U> Deref for MemberWithUser<U> {
    type Target = Member;

    fn deref(&self) -> &Member {
        &self.member
    }
}

/// The organization `tenant` is, or belongs to.
pub(crate) async fn organization_of<T: Tenant>(tenant: &T) -> laravel::Result<Organization> {
    match (tenant as &dyn Any).downcast_ref::<Organization>() {
        Some(organization) => Ok(organization.clone()),
        None => central(|| Organization::find_or_fail(tenant.organization_id())).await,
    }
}

/// Every row of the organization, or of one user in it.
async fn rows(organization_id: i64, user_id: Option<i64>) -> laravel::Result<Vec<Membership>> {
    let mut query = Membership::query().filter(Membership::organization_id.eq(organization_id));
    if let Some(user_id) = user_id {
        query = query.filter(Membership::user_id.eq(user_id));
    }
    central(|| query.order_by(Membership::id).get()).await
}

/// The user's role in `tenant` and whether it's inherited, from the organization's `rows`: the
/// override nearest to `tenant`, else the organization role. `None` when they aren't in the
/// organization, or are its owner, whom the caller checks first.
fn effective<T: Tenant>(tenant: &T, user_id: i64, rows: &[Membership]) -> Option<(Role, bool)> {
    let joined = |level: &str, id: i64| {
        rows.iter()
            .find(|row| row.user_id == user_id && row.level == level && row.tenant_id == id)
    };
    let member = joined(Organization::LEVEL, tenant.organization_id())?;
    if T::LEVEL != Organization::LEVEL && tenant.owner_id() == user_id {
        return Some((Role::Owner, false));
    }
    let own = (T::LEVEL, tenant.__id());
    for (level, id) in std::iter::once(own).chain(tenant.parents()) {
        if level == Organization::LEVEL {
            break;
        }
        if let Some(row) = joined(level, id) {
            return Some((row.role, level != T::LEVEL));
        }
    }
    Some((member.role, T::LEVEL != Organization::LEVEL))
}

pub(crate) async fn role_of<T: Tenant>(tenant: &T, user_id: i64) -> laravel::Result<Option<Role>> {
    let organization = organization_of(tenant).await?;
    let rows = rows_of(&organization, user_id).await?;
    Ok(role_from(&organization, tenant, user_id, &rows))
}

/// The user's rows in `organization`, which [`role_from`] reads: none for its owner, who needs
/// none.
pub(crate) async fn rows_of(
    organization: &Organization,
    user_id: i64,
) -> laravel::Result<Vec<Membership>> {
    if organization.owner_id == user_id {
        return Ok(Vec::new());
    }
    rows(organization.id, Some(user_id)).await
}

/// The user's role in `tenant`, `organization` or one of its projects, from their [`rows_of`] it.
pub(crate) fn role_from<T: Tenant>(
    organization: &Organization,
    tenant: &T,
    user_id: i64,
    rows: &[Membership],
) -> Option<Role> {
    if organization.owner_id == user_id {
        return Some(Role::Owner);
    }
    effective(tenant, user_id, rows).map(|(role, _)| role)
}

pub(crate) async fn members<T: Tenant>(tenant: &T) -> laravel::Result<Vec<Member>> {
    let organization = organization_of(tenant).await?;
    let rows = rows(organization.id, None).await?;
    let owner = Member {
        user_id: organization.owner_id,
        role: Role::Owner,
        inherited: T::LEVEL != Organization::LEVEL,
        joined_at: organization.created_at,
    };
    // Each member's rows apart, so finding their role reads theirs alone...
    let mut joined = Vec::new();
    let mut by_user: HashMap<i64, Vec<Membership>> = HashMap::new();
    for row in rows {
        if row.level == Organization::LEVEL {
            joined.push((row.user_id, row.created_at));
        }
        by_user.entry(row.user_id).or_default().push(row);
    }
    let members = joined.into_iter().filter_map(|(user_id, joined_at)| {
        let (role, inherited) = effective(tenant, user_id, &by_user[&user_id])?;
        Some(Member {
            user_id,
            role,
            inherited,
            joined_at,
        })
    });
    Ok(std::iter::once(owner).chain(members).collect())
}

/// The role a caller may give: configured, and not owner.
fn assignable(role: Role) -> laravel::Result<Role> {
    if role == Role::Owner {
        return Err(Error::OwnerIsTransferred.into());
    }
    Ok(Role::from_name(role.name())?)
}

pub(crate) async fn add<T: Tenant>(
    tenant: &T,
    user_id: i64,
    role: Role,
) -> laravel::Result<Member> {
    let role = assignable(role)?;
    let organization = organization_of(tenant).await?;
    if T::LEVEL != Organization::LEVEL {
        return set_override(tenant, &organization, user_id, role).await;
    }
    let row = service_provider::one_join_at_a_time(&organization, || async {
        if role_of(&organization, user_id).await?.is_some() {
            return Err(Error::AlreadyAMember {
                organization: organization.name.clone(),
            }
            .into());
        }
        service_provider::check_seats(&organization, 1).await?;
        join(&organization, user_id, role).await
    })
    .await?;
    MemberJoined {
        organization,
        user_id,
        role,
        invitation: None,
    }
    .dispatch()
    .await?;
    Ok(Member {
        user_id,
        role,
        inherited: false,
        joined_at: row.created_at,
    })
}

/// Adds the organization's row for a new member, with a configured role: an invitation's or a
/// domain's may be one the application has since taken out.
pub(crate) async fn join(
    organization: &Organization,
    user_id: i64,
    role: Role,
) -> laravel::Result<Membership> {
    let role = Role::from_name(role.name())?;
    central(|| {
        create!(Membership {
            organization_id: organization.id,
            user_id,
            level: Organization::LEVEL,
            tenant_id: organization.id,
            role,
        })
    })
    .await
}

pub(crate) async fn update_role<T: Tenant>(
    tenant: &T,
    user_id: i64,
    role: Role,
) -> laravel::Result<Member> {
    let role = assignable(role)?;
    let organization = organization_of(tenant).await?;
    if T::LEVEL != Organization::LEVEL {
        return set_override(tenant, &organization, user_id, role).await;
    }
    if organization.owner_id == user_id {
        return Err(Error::OwnerCannotChange {
            organization: organization.name,
        }
        .into());
    }
    let mut row = Membership::of(
        organization.id,
        user_id,
        Organization::LEVEL,
        organization.id,
    )
    .await?
    .ok_or(Error::NotAMember)?;
    let from = row.role;
    central(|| update!(row { role })).await?;
    if from != role {
        RoleChanged {
            organization: organization.clone(),
            level: T::LEVEL,
            tenant_id: organization.id,
            user_id,
            from,
            to: role,
        }
        .dispatch()
        .await?;
    }
    Ok(Member {
        user_id,
        role,
        inherited: false,
        joined_at: row.created_at,
    })
}

/// Sets the user's role in a project or another level below the organization.
async fn set_override<T: Tenant>(
    tenant: &T,
    organization: &Organization,
    user_id: i64,
    role: Role,
) -> laravel::Result<Member> {
    if organization.owner_id == user_id {
        return Err(Error::OwnerCannotChange {
            organization: organization.name.clone(),
        }
        .into());
    }
    let rows = rows(organization.id, Some(user_id)).await?;
    let Some((from, _)) = effective(tenant, user_id, &rows) else {
        return Err(Error::NotInOrganization {
            organization: organization.name.clone(),
        }
        .into());
    };
    let joined_at = rows
        .iter()
        .find(|row| row.level == Organization::LEVEL)
        .map_or(organization.created_at, |row| row.created_at);
    // One statement, so another server giving a role here at once can't fail it...
    let row = row!([Membership {
        organization_id: organization.id,
        user_id,
        level: T::LEVEL,
        tenant_id: tenant.__id(),
        role,
    }]);
    central(|| {
        Membership::upsert(
            row,
            (
                Membership::user_id,
                Membership::level,
                Membership::tenant_id,
            ),
            [Membership::role],
        )
    })
    .await?;
    if from != role {
        RoleChanged {
            organization: organization.clone(),
            level: T::LEVEL,
            tenant_id: tenant.__id(),
            user_id,
            from,
            to: role,
        }
        .dispatch()
        .await?;
    }
    Ok(Member {
        user_id,
        role,
        inherited: false,
        joined_at,
    })
}

pub(crate) async fn remove<T: Tenant>(tenant: &T, user_id: i64) -> laravel::Result<()> {
    let organization = organization_of(tenant).await?;
    if organization.owner_id == user_id {
        return Err(Error::OwnerCannotChange {
            organization: organization.name,
        }
        .into());
    }
    if T::LEVEL != Organization::LEVEL {
        let Some(row) = Membership::of(organization.id, user_id, T::LEVEL, tenant.__id()).await?
        else {
            return Ok(());
        };
        let from = row.role;
        central(|| row.delete()).await?;
        let to = role_of(tenant, user_id).await?.unwrap_or(from);
        if from != to {
            RoleChanged {
                organization,
                level: T::LEVEL,
                tenant_id: tenant.__id(),
                user_id,
                from,
                to,
            }
            .dispatch()
            .await?;
        }
        return Ok(());
    }
    // Never the owner as stored, whom a copy from before a transfer doesn't know...
    let owner = Organization::query()
        .filter(Organization::id.eq(organization.id))
        .select_column(Organization::owner_id);
    let removed = central(|| {
        Membership::query()
            .filter(
                Membership::organization_id.eq(organization.id)
                    & Membership::user_id.eq(user_id)
                    & Membership::user_id.is_not_in(owner),
            )
            .delete()
    })
    .await?;
    if removed == 0 {
        return Err(Error::NotAMember.into());
    }
    MemberRemoved {
        organization,
        user_id,
    }
    .dispatch()
    .await
}

/// The organizations the user owns or is a member of, oldest first, without trashed ones.
pub(crate) async fn organizations_of(user_id: i64) -> laravel::Result<Vec<Organization>> {
    let joined = Membership::query()
        .filter(Membership::user_id.eq(user_id) & Membership::level.eq(Organization::LEVEL))
        .select_column(Membership::organization_id);
    // Two reads in one, each by its index, which an `or` of the two would scan past...
    let active = || Organization::query().filter(Organization::deleted_at.is_null());
    let mut organizations = central(|| {
        laravel::db::union_all([
            active().filter(Organization::owner_id.eq(user_id)),
            active().filter(Organization::id.is_in(joined)),
        ])
        .get()
    })
    .await?;
    organizations.sort_unstable_by_key(|organization| organization.id);
    organizations.dedup_by_key(|organization| organization.id);
    Ok(organizations)
}
