use std::fmt;
use std::str::FromStr;

use laravel::config::{Env, Section};
use laravel::time::ExactDuration;

use crate::Role;

/// The `organization` configuration, read from the environment. Change it in `src/app.rs`:
///
/// ```no_run
/// use laravel::Application;
/// use laravel_organization::{OrganizationConfig, Resolver};
///
/// Application::configure().with_config(|config, _| {
///     config.section_mut::<OrganizationConfig>().resolvers = vec![Resolver::Header];
/// });
/// ```
#[derive(Clone, Debug, Section)]
pub struct OrganizationConfig {
    /// How [`IdentifyOrganization`](struct@crate::IdentifyOrganization) finds the current organization,
    /// tried in order until one names an organization: `ORGANIZATION_RESOLVERS`, as in
    /// `path,header,session`. Every resolver, in [`Resolver::ALL`]'s order, by default.
    #[env(with = resolvers, default = Resolver::ALL.to_vec())]
    pub resolvers: Vec<Resolver>,
    /// The header that names the organization by its slug, for API clients.
    #[env("ORGANIZATION_HEADER", default = "X-Organization")]
    pub header: String,
    /// The header that names the current project by its slug.
    #[env("ORGANIZATION_PROJECT_HEADER", default = "X-Project")]
    pub project_header: String,
    /// The domain whose subdomains are organizations' slugs, as `acme.example.com` is Acme's.
    /// `APP_URL`'s host when it isn't set.
    #[env("ORGANIZATION_DOMAIN")]
    pub domain: Option<String>,
    /// Whether organizations have projects. Without them, the `projects` table isn't created
    /// and requests don't name a project: organizations are the only level.
    #[env("ORGANIZATION_PROJECTS", default = true)]
    pub projects: bool,
    /// Give every new user a personal organization, as Jetstream gives a personal team.
    #[env("ORGANIZATION_PERSONAL", default = false)]
    pub personal: bool,
    /// How long an invitation lasts unless it says otherwise: 7 days.
    #[env("ORGANIZATION_INVITATION_LIFETIME", minutes, default = 10080)]
    pub invitation_lifetime: ExactDuration,
    /// The page that accepts an invitation, with `{token}` where the invitation's token goes.
    /// Route it to a handler that calls [`Invitation::accept`](crate::Invitation::accept).
    #[env("ORGANIZATION_INVITATION_URL", default = "/invitations/{token}")]
    pub invitation_url: String,
    /// The name a custom domain's TXT record goes under, before the domain:
    /// `ORGANIZATION_VERIFICATION_RECORD`; when it isn't set, as
    /// [`verification_record`](crate::OrganizationServiceProvider::verification_record) says,
    /// else `_laravel-organization`.
    #[env("ORGANIZATION_VERIFICATION_RECORD")]
    pub verification_record: Option<String>,
    /// The text that record holds, before the domain's token:
    /// `ORGANIZATION_VERIFICATION_PREFIX`; when it isn't set, as
    /// [`verification_record`](crate::OrganizationServiceProvider::verification_record) says,
    /// else `laravel-organization-verification=`.
    #[env("ORGANIZATION_VERIFICATION_PREFIX")]
    pub verification_prefix: Option<String>,
    /// How many days a [trashed](crate::Organization::trash) organization waits before the
    /// daily `organization:purge` [purges](crate::Organization::purge) it: 30.
    #[env("ORGANIZATION_PURGE_AFTER_DAYS", default = 30)]
    pub purge_after_days: u32,
    /// Whether a server with [`row_level_security`](crate::OrganizationServiceProvider::row_level_security)
    /// refuses to start on PostgreSQL when the policies can't hold, rather than warn: its database
    /// role is a superuser or has `BYPASSRLS`, a table still has the policy from before 0.4, or a
    /// scoped table has none.
    /// `ORGANIZATION_REQUIRE_RLS`; when it isn't set, as
    /// [`require_row_level_security`](crate::OrganizationServiceProvider::require_row_level_security)
    /// says, else off. Set it `false` for a command that runs as the database's owner, as
    /// `migrate`.
    #[env("ORGANIZATION_REQUIRE_RLS")]
    pub require_row_level_security: Option<bool>,
    /// Whether each organization has a database of its own, which the provider sets from its
    /// [`Isolation`](crate::Isolation).
    #[doc(hidden)]
    #[section(default = false)]
    pub own_databases: bool,
    /// Every role, highest first. Set it with
    /// [`OrganizationServiceProvider::roles`](crate::OrganizationServiceProvider::roles).
    #[section(default = Role::DEFAULT.to_vec())]
    pub roles: Vec<Role>,
}

/// One way [`IdentifyOrganization`](struct@crate::IdentifyOrganization) finds the current organization.
///
/// ```
/// use laravel_organization::Resolver;
///
/// assert_eq!("subdomain".parse::<Resolver>(), Ok(Resolver::Subdomain));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolver {
    /// The request's host is one of an organization's [verified](crate::Domain::verify) custom
    /// domains.
    Domain,
    /// The request's host is a subdomain of `ORGANIZATION_DOMAIN`, the organization's slug.
    Subdomain,
    /// The route's `{organization}` parameter is the organization's slug, as in
    /// `/{organization}/invoices`.
    Path,
    /// The `X-Organization` header is the organization's slug.
    Header,
    /// The organization the user last [switched to](crate::HasOrganizations::switch_to), else
    /// their personal organization, else the first they joined.
    Session,
}

impl Resolver {
    /// Every resolver, in the default order.
    pub const ALL: [Self; 5] = [
        Self::Domain,
        Self::Subdomain,
        Self::Path,
        Self::Header,
        Self::Session,
    ];

    /// The resolver's name in `ORGANIZATION_RESOLVERS`.
    ///
    /// ```
    /// assert_eq!(laravel_organization::Resolver::Header.name(), "header");
    /// ```
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::Subdomain => "subdomain",
            Self::Path => "path",
            Self::Header => "header",
            Self::Session => "session",
        }
    }
}

impl fmt::Display for Resolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

impl FromStr for Resolver {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|resolver| resolver.name() == name.trim())
            .ok_or_else(|| {
                format!("`{name}` isn't a resolver: use domain, subdomain, path, header or session")
            })
    }
}

fn resolvers(env: &Env) -> Option<Vec<Resolver>> {
    let names = env.get::<String>("ORGANIZATION_RESOLVERS")?;
    let resolvers = names
        .split(',')
        .filter(|name| !name.trim().is_empty())
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>();
    match resolvers {
        Ok(resolvers) => Some(resolvers),
        Err(error) => {
            tracing::error!(%error, "ORGANIZATION_RESOLVERS is ignored");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolvers_parse_by_name() {
        assert_eq!(" path".parse::<Resolver>(), Ok(Resolver::Path));
        assert!(
            "cookie"
                .parse::<Resolver>()
                .unwrap_err()
                .contains("domain, subdomain")
        );
    }
}
