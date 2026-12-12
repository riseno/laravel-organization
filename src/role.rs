use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, PoisonError};

use laravel::db::{Decode, Nullable, Row, Value};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{Error, OrganizationConfig};

/// What a member may do in an organization or a project.
///
/// `Owner`, `Admin` and `Member` come built in. Add your own with [`Role::custom`], and list every
/// role, highest first, with [`OrganizationServiceProvider::roles`](crate::OrganizationServiceProvider::roles).
/// A role compares by its name and is stored as its name.
///
/// ```
/// use laravel_organization::Role;
///
/// const BILLING: Role = Role::custom("billing");
///
/// assert_eq!(Role::Admin.name(), "admin");
/// assert_eq!(BILLING.to_string(), "billing");
/// assert_eq!(Role::custom("admin"), Role::Admin);
/// ```
///
/// An application's own enum works wherever a role goes, through `From<YourRole> for Role`.
///
/// A role is a form field too: it accepts the name of a configured role, never `owner`, which only
/// [`transfer_ownership`](crate::Organization::transfer_ownership) gives, and any other name fails
/// the field with Laravel's "The selected role is invalid.". Its `invalid` message can list the
/// roles instead:
///
/// ```no_run
/// use laravel_organization::Role;
///
/// #[laravel::input]
/// #[validate(authenticated)]
/// pub struct InviteMember {
///     #[validate(required, email)]
///     email: String,
///     #[validate(required, invalid = "The role must be one of: admin, member.")]
///     role: Role,
/// }
/// ```
#[derive(Clone, Copy, Debug, Eq)]
pub enum Role {
    /// Owns the organization: one per organization, changed by
    /// [`transfer_ownership`](crate::Organization::transfer_ownership).
    Owner,
    /// Manages members, invitations and settings.
    Admin,
    /// Works in the organization.
    Member,
    /// A role of the application's, such as `Role::custom("billing")`.
    Custom(&'static str),
}

impl Role {
    /// The roles an application has unless it lists its own: owner, admin and member.
    pub const DEFAULT: [Self; 3] = [Self::Owner, Self::Admin, Self::Member];

    /// A role of your own, named as it's stored, such as `"billing"`.
    ///
    /// ```
    /// use laravel_organization::Role;
    ///
    /// const BILLING: Role = Role::custom("billing");
    /// ```
    #[must_use]
    pub const fn custom(name: &'static str) -> Self {
        Self::Custom(name)
    }

    /// The role's name, as the database stores it: `"owner"`, `"admin"`, `"member"`, or a custom
    /// role's own.
    ///
    /// ```
    /// assert_eq!(laravel_organization::Role::Owner.name(), "owner");
    /// ```
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Custom(name) => name,
        }
    }

    /// The configured role named `name`.
    pub(crate) fn from_name(name: &str) -> Result<Self, Error> {
        let roles = configured();
        roles
            .iter()
            .copied()
            .find(|role| role.name() == name)
            .ok_or_else(|| Error::UnknownRole {
                role: name.to_owned(),
                roles: list(&roles),
            })
    }

    /// Whether this role is `other` or ranks above it in the configured roles.
    pub(crate) fn is_at_least(self, other: Self) -> bool {
        let roles = configured();
        let rank = |role: Self| roles.iter().position(|known| *known == role);
        matches!((rank(self), rank(other)), (Some(this), Some(other)) if this <= other)
    }
}

/// The application's roles, highest first. Outside an application, the default roles.
pub(crate) fn configured() -> Vec<Role> {
    if laravel::context::Context::current().is_none() {
        return Role::DEFAULT.to_vec();
    }
    laravel::config()
        .section::<OrganizationConfig>()
        .roles
        .clone()
}

/// The roles' names, for error messages.
pub(crate) fn list(roles: &[Role]) -> String {
    roles
        .iter()
        .map(|role| role.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Checks the roles an application lists, when it starts.
pub(crate) fn check(roles: &[Role]) -> Result<(), String> {
    if !roles.contains(&Role::Owner) {
        return Err(format!(
            "OrganizationServiceProvider::roles must list Role::Owner, which owns each organization; it lists {}",
            list(roles)
        ));
    }
    if roles.len() < 2 {
        return Err("OrganizationServiceProvider::roles must list a role besides Role::Owner, for the members".to_owned());
    }
    for (index, role) in roles.iter().enumerate() {
        if role.name().is_empty() || roles[..index].contains(role) {
            return Err(format!(
                "OrganizationServiceProvider::roles lists `{}` twice or with an empty name",
                role.name()
            ));
        }
    }
    Ok(())
}

/// Checks the permissions an application lists for its roles, when it starts.
pub(crate) fn check_permissions(
    roles: &[Role],
    permissions: &HashMap<Role, Vec<String>>,
) -> Result<(), String> {
    for (role, permissions) in permissions {
        if *role == Role::Owner {
            return Err("OrganizationServiceProvider::permissions lists permissions for Role::Owner, who has every permission already: list them for the other roles".to_owned());
        }
        if !roles.contains(role) {
            return Err(format!(
                "OrganizationServiceProvider::permissions names `{role}`, which OrganizationServiceProvider::roles doesn't list: it lists {}",
                list(roles)
            ));
        }
        if let Some(empty) = permissions
            .iter()
            .find(|permission| permission.split(':').any(str::is_empty))
        {
            return Err(format!(
                "OrganizationServiceProvider::permissions gives `{role}` the permission `{empty}`, which has an empty part: name each part, as `invoices:update` or `invoices:*`"
            ));
        }
    }
    Ok(())
}

/// Whether the permission a role has, such as `invoices:*`, covers the one asked for, such as
/// `invoices:update`. Parts are separated by `:`; a `*` part stands for any one part, and a last
/// `*` for all the rest.
pub(crate) fn covers(granted: &str, wanted: &str) -> bool {
    let (mut granted, mut wanted) = (granted.split(':'), wanted.split(':'));
    loop {
        match (granted.next(), wanted.next()) {
            (None, None) => return true,
            (Some("*"), Some(_)) if granted.clone().next().is_none() => return true,
            (Some(granted), Some(wanted)) if granted == "*" || granted == wanted => {}
            _ => return false,
        }
    }
}

impl PartialEq for Role {
    fn eq(&self, other: &Self) -> bool {
        self.name() == other.name()
    }
}

impl Hash for Role {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name().hash(state);
    }
}

impl fmt::Display for Role {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

impl Serialize for Role {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// Deserializes a role a caller may give, as from a form: a configured one, not the owner, else
/// an unknown choice, which a form words "The selected role is invalid.". The database's rows
/// decode through [`Decode`], which takes the owner too.
impl<'de> Deserialize<'de> for Role {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        match Self::from_name(&name) {
            Ok(role) if role != Self::Owner => Ok(role),
            _ => Err(serde::de::Error::unknown_variant(&name, &[])),
        }
    }
}

/// Validation's rules read a role field as its name.
impl laravel::validation::__private::Project for Role {
    fn project<'a>(
        &'a self,
        _: Option<&'a laravel::validation::InputValue>,
        _: &laravel::validation::__private::ProjectContext,
    ) -> laravel::validation::__private::Decoded<'a> {
        laravel::validation::__private::project_enum(self)
    }
}

impl From<Role> for Value<'static> {
    fn from(role: Role) -> Self {
        Value::Text(Some(Cow::Borrowed(role.name())))
    }
}

impl<'a> From<&'a Role> for Value<'a> {
    fn from(role: &'a Role) -> Self {
        (*role).into()
    }
}

impl Nullable for Role {
    fn null() -> Value<'static> {
        Value::Text(None)
    }
}

impl Decode for Role {
    fn decode(row: &Row, index: usize) -> laravel::Result<Self> {
        let name = String::decode(row, index)?;
        Ok(Self::from_name(&name).unwrap_or_else(|_| unlisted(&name)))
    }
}

/// A role a row keeps that the application no longer lists. It ranks below every listed role and
/// has no permissions, so its members keep their place in the lists but can do nothing a role
/// allows. Warns the first time each one turns up.
fn unlisted(name: &str) -> Role {
    static UNLISTED: Mutex<Vec<Role>> = Mutex::new(Vec::new());
    let mut unlisted = UNLISTED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(role) = unlisted.iter().find(|role| role.name() == name) {
        return *role;
    }
    tracing::warn!(
        target: "laravel_organization",
        role = name,
        "rows keep the role `{name}`, which `OrganizationServiceProvider::roles` doesn't list: its members rank below every role and have no permissions until the rows move to a listed role"
    );
    // A custom role's name is `'static`: leaked once for each name the rows keep. Roles compare by
    // name, so a built-in one's, as `member`, is that role still...
    let role = Role::Custom(Box::leak(name.into()));
    unlisted.push(role);
    role
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_compare_by_name() {
        assert_eq!(Role::custom("owner"), Role::Owner);
        assert_ne!(Role::custom("billing"), Role::Member);
    }

    #[test]
    fn the_default_roles_rank_owner_admin_member() {
        assert!(Role::Owner.is_at_least(Role::Admin));
        assert!(Role::Admin.is_at_least(Role::Admin));
        assert!(!Role::Member.is_at_least(Role::Admin));
        assert!(!Role::custom("billing").is_at_least(Role::Member));
    }

    #[test]
    fn a_role_list_needs_an_owner_and_unique_names() {
        assert!(check(&Role::DEFAULT).is_ok());
        assert!(
            check(&[Role::Admin, Role::Member])
                .unwrap_err()
                .contains("Role::Owner")
        );
        assert!(check(&[Role::Owner]).is_err());
        assert!(check(&[Role::Owner, Role::Member, Role::custom("member")]).is_err());
    }

    #[test]
    fn a_star_covers_one_part_or_at_the_end_the_rest() {
        for (granted, wanted, covered) in [
            ("invoices:update", "invoices:update", true),
            ("invoices:update", "invoices:delete", false),
            ("invoices:*", "invoices:update", true),
            ("invoices:*", "invoices:lines:update", true),
            ("invoices:*", "invoices", false),
            ("invoices", "invoices:update", false),
            ("*:create", "invoices:create", true),
            ("*:create", "invoices:update", false),
            ("*:create", "invoices:lines:create", false),
            ("*", "invoices:update", true),
            ("*", "billing", true),
            ("invoices:update", "invoices:*", false),
        ] {
            assert_eq!(
                covers(granted, wanted),
                covered,
                "{granted} covers {wanted}"
            );
        }
    }
}
