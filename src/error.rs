use std::fmt;

use laravel::errors::Status;

/// What organizations, members, invitations and scoped models fail with.
///
/// `?` turns it into `laravel::Error` with the status each variant names. Match it with
/// `error.downcast_ref::<laravel_organization::Error>()`:
///
/// ```
/// use laravel_organization::Error;
///
/// fn needs_an_upgrade(error: &laravel::Error) -> bool {
///     matches!(error.downcast_ref::<Error>(), Some(Error::SeatLimitReached { .. }))
/// }
/// ```
///
/// A refusal's message, which a `4xx` response shows, is for the end user: what they can do, in
/// plain words. What the developer can do instead is in its `Debug`, which `unwrap` prints, in
/// the log at `debug` when it's rendered, and in each variant's documentation here.
#[derive(Clone, PartialEq, Eq, thiserror::Error, Status)]
#[non_exhaustive]
pub enum Error {
    /// Code that needs the current organization ran without one.
    #[error(
        "No organization is current. Put `IdentifyOrganization` on the route, or run the code inside `organization.execute(..)`. To read every organization's rows, use `without_organization_scope()` in a shared database, or each organization's `execute` with a database for each."
    )]
    NoCurrentOrganization,
    /// A queued job dispatched inside an organization ran in none, since its `middleware`
    /// doesn't return [`InOrganization`](struct@crate::InOrganization).
    #[error(
        "This job was dispatched inside an organization, but it runs in none: return `laravel_organization::InOrganization` from the job's `middleware`, which reloads the organization and project it was dispatched in."
    )]
    JobNotInOrganization,
    /// The organization or project a queued job was dispatched in was trashed or deleted since,
    /// so [`InOrganization`](struct@crate::InOrganization) fails the job, as a job whose model is gone
    /// fails.
    #[error(
        "The {level} this job was dispatched in, {id}, is trashed or deleted, so it won't run."
    )]
    TenantGone {
        /// `organization` or `project`.
        level: &'static str,
        /// The organization's or project's key.
        id: i64,
    },
    /// Code that needs the current project ran without one.
    #[error(
        "No project is current. Name it in the route's `{{project}}` parameter or the `X-Project` header, or run the code inside `project.execute(..)`."
    )]
    NoCurrentProject,
    /// A query reads or changes a scoped model's table without its tenant column, so it would
    /// see every organization's rows.
    #[error(
        "`{model}` is scoped to the current {level}, but this query reads or changes `{table}` without `{column}`, so it would see every {level}'s rows. Start it from `{model}::scoped()`, filter a relation with `.filter({model}::tenant_scope())`, or read across tenants with `{model}::without_organization_scope()`. A `unique` or `exists` rule takes `filter = {model}::tenant_scope()`, or use `Rule::unique_in_organization(..)`."
    )]
    UnscopedQuery {
        /// The model, such as `Invoice`.
        model: &'static str,
        /// The model's table.
        table: &'static str,
        /// The tenant column, `organization_id` or `project_id`.
        column: &'static str,
        /// `organization` or `project`.
        level: &'static str,
    },
    /// An insert of a scoped model's table ran no hooks, as `Invoice::insert` and
    /// `db::table("invoices").insert(..)` don't, so nothing filled in or checked its tenant.
    #[error(
        "`{model}::insert` and `db::table(\"{table}\").insert(..)` run no hooks, so nothing fills in or checks `{column}`, and the rows could go to any {level}. Create them with `create!({model} {{ .. }})` or a list, `create!([..])`, which fill in the current {level}, or insert inside `without_organization_scope(..)`, naming each row's `{column}`."
    )]
    UnscopedInsert {
        /// The model, such as `Invoice`.
        model: &'static str,
        /// The model's table.
        table: &'static str,
        /// The tenant column, `organization_id` or `project_id`.
        column: &'static str,
        /// `organization` or `project`.
        level: &'static str,
    },
    /// A write would put a row in, or change a row of, another tenant than the current one.
    /// Write it inside `without_organization_scope(..)` if you mean to.
    #[error("This {model} belongs to another {level}, so it can't be saved here.")]
    #[status(403)]
    CrossTenantWrite {
        /// The model, such as `Invoice`.
        model: &'static str,
        /// `organization` or `project`.
        level: &'static str,
    },
    /// With [`DatabasePerOrganization`](crate::DatabasePerOrganization), a query of a table in
    /// each organization's database ran inside an organization on another database: the central
    /// one, inside [`central`](crate::central) or after
    /// [`make_current`](crate::Organization::make_current), which doesn't switch databases, or
    /// another organization's, through a model read there.
    #[error(
        "`{table}` is in each organization's own database, but this query runs on another one: the central database, inside `central(..)` or after `make_current()`, which doesn't switch databases, or another organization's, through a model read there. Run the code inside `organization.execute(..)`, query `{table}` outside `central(..)`, and read the model again in the organization the code runs in."
    )]
    NotInOrganizationDatabase {
        /// The table, such as `members`.
        table: &'static str,
    },
    /// The request names an organization that isn't there, or doesn't name one at all.
    #[error("No organization matches \"{0}\".")]
    #[status(404)]
    OrganizationNotFound(String),
    /// No resolver found an organization's name in the request. On a route with a session, the
    /// session names the user's last, personal or first organization, so this means they
    /// belong to none. `ORGANIZATION_RESOLVERS` lists where
    /// [`IdentifyOrganization`](struct@crate::IdentifyOrganization) looks.
    #[error(
        "This request doesn't name an organization: name it in the path, the subdomain or the X-Organization header."
    )]
    #[status(404)]
    NoOrganizationNamed,
    /// Projects are turned off, with `ORGANIZATION_PROJECTS=false`.
    #[error(
        "Projects are turned off: set `ORGANIZATION_PROJECTS=true` to give organizations projects."
    )]
    ProjectsTurnedOff,
    /// The request names a project that isn't in the current organization.
    #[error("No project in this organization matches \"{0}\".")]
    #[status(404)]
    ProjectNotFound(String),
    /// A guest asked for an organization's page. Put `Authenticate` before
    /// `IdentifyOrganization` on the route, so a guest is sent to sign in.
    #[error("Sign in first.")]
    #[status(401)]
    Unauthenticated,
    /// The user isn't a member of the organization. It doesn't name the organization, which
    /// someone who tries its slug shouldn't learn.
    #[error(
        "You aren't a member of this organization. Ask its owner or an admin to invite you, or switch to one of your own."
    )]
    #[status(403)]
    NotAMember,
    /// A route behind [`RequireRole`](crate::RequireRole) for a member whose role is below it.
    #[error("{}", missing_role(role, level))]
    #[status(403)]
    MissingRole {
        /// The role the route asks for.
        role: &'static str,
        /// `organization` or `project`.
        level: &'static str,
    },
    /// A route behind [`RequirePermission`](crate::RequirePermission) for a member whose role
    /// doesn't have the permission.
    #[error("{}", missing_permission(permission, level, *owner_only))]
    #[status(403)]
    MissingPermission {
        /// The permission the route asks for, such as `invoices:update`.
        permission: &'static str,
        /// `organization` or `project`.
        level: &'static str,
        /// Whether only the owner has it, as no role's permissions cover it, so the message
        /// says to ask the owner rather than for a role.
        owner_only: bool,
    },
    /// The organization is suspended, so its pages are closed until it's unsuspended.
    #[error(
        "{organization} is suspended. Ask its owner, or support, to restore it; nothing in it was deleted."
    )]
    #[status(403)]
    Suspended {
        /// The organization's name.
        organization: String,
    },
    /// The user is a member already.
    #[error("This user is already a member of {organization}.")]
    #[status(409)]
    AlreadyAMember {
        /// The organization's name.
        organization: String,
    },
    /// The address has a pending invitation already.
    #[error(
        "{email} has a pending invitation to {organization} already. Revoke it to send another."
    )]
    #[status(409)]
    AlreadyInvited {
        /// The invited address.
        email: String,
        /// The organization's name.
        organization: String,
    },
    /// The organization's plan has no seat left. Raise it with `Plan::new(..).seats(..)` in the
    /// application's [`PlanProvider`](crate::PlanProvider).
    #[error(
        "{organization} has used all {seats} of its seats. Remove a member or revoke an invitation, or upgrade the plan."
    )]
    #[status(403)]
    SeatLimitReached {
        /// The organization's name.
        organization: String,
        /// How many members the plan allows.
        seats: u64,
    },
    /// The organization's plan allows no more of a limit, such as `projects`. Raise it with
    /// `Plan::new(..).max("projects", ..)` in the application's
    /// [`PlanProvider`](crate::PlanProvider).
    #[error("{}", plan_limit(plan, limit, *allowed))]
    #[status(403)]
    PlanLimitReached {
        /// The plan's name.
        plan: String,
        /// The limit, such as `projects`.
        limit: String,
        /// How many the plan allows.
        allowed: u64,
    },
    /// An organization's `plan` setting names a plan the list doesn't have.
    #[error(
        "No plan is named `{plan}`: the plans are {plans}. Set the organization's `plan` setting to one of them, or add it to `OrganizationServiceProvider::plans`."
    )]
    UnknownPlan {
        /// The name the setting holds.
        plan: String,
        /// The plans' names.
        plans: String,
    },
    /// The invitation ran out.
    #[error("This invitation expired. Ask for a new one.")]
    #[status(410)]
    InvitationExpired,
    /// The invitation was revoked, accepted or declined, and can't be used again.
    #[error("This invitation was {0} already.")]
    #[status(410)]
    InvitationClosed(&'static str),
    /// The invitation was sent to another address.
    #[error("This invitation is for {email}. Sign in with that address to accept it.")]
    #[status(403)]
    WrongRecipient {
        /// The invited address.
        email: String,
    },
    /// Only an email invitation has someone to decline it.
    #[error("A link invitation has no recipient to decline it. Revoke it instead.")]
    #[status(409)]
    LinkCannotBeDeclined,
    /// No invitation has the token.
    #[error("No invitation matches this link. It may have been revoked; ask for a new one.")]
    #[status(404)]
    InvitationNotFound,
    /// No open code invitation has the code: none was made with it, or it's used up, revoked,
    /// declined or expired, as [`Invitation::find_by_code_or_fail`](crate::Invitation::find_by_code_or_fail)
    /// finds them.
    #[error("No open code matches. Check it, or ask for a new one.")]
    #[status(404)]
    CodeNotFound,
    /// The organization's owner can't be removed, demoted or overridden:
    /// `organization.transfer_ownership(&new_owner)` moves the role first.
    #[error(
        "The owner of {organization} keeps that role until they transfer ownership to someone else."
    )]
    #[status(409)]
    OwnerCannotChange {
        /// The organization's name.
        organization: String,
    },
    /// Ownership moves with `organization.transfer_ownership(&user)`, not with `Role::Owner`.
    #[error("Nobody can be given the owner role: the owner transfers ownership instead.")]
    #[status(422)]
    OwnerIsTransferred,
    /// A transfer of ownership from an owner who no longer is one, as another transfer, from
    /// another copy of the organization or another server, went first. Load the organization
    /// again, with `Organization::find_or_fail(id)`, and transfer from that.
    #[error("Who owns {organization} changed meanwhile. Reload the page and try again.")]
    #[status(409)]
    OwnershipChanged {
        /// The organization's name.
        organization: String,
    },
    /// A project's role needs the user in the organization first, with
    /// `organization.add_member(&user, role)`.
    #[error("This user isn't a member of {organization}. Add them to it first.")]
    #[status(409)]
    NotInOrganization {
        /// The organization's name.
        organization: String,
    },
    /// The role isn't one of the application's roles.
    #[error("`{role}` isn't one of the roles `OrganizationServiceProvider::roles` lists: {roles}.")]
    UnknownRole {
        /// The role's name.
        role: String,
        /// The configured roles' names.
        roles: String,
    },
    /// The user model has no email address for an email invitation to match.
    #[error(
        "`{0}` has no `email` column, so an email invitation can't be matched to it. Implement `HasOrganizations::invitation_email` for it."
    )]
    NoEmail(&'static str),
    /// A setting doesn't decode as the type it's read as, or a value to set doesn't serialize.
    #[error(
        "The `{key}` setting can't be read or written as asked: {reason}. Read it as the type it was saved as, or save it again with `settings_mut().set(\"{key}\", ..)`."
    )]
    InvalidSetting {
        /// The setting's dotted key, such as `billing.currency`.
        key: String,
        /// Why it doesn't decode.
        reason: String,
    },
    /// The signed-in user may not impersonate this member.
    #[error(
        "You may not impersonate this member of {organization}: an admin or the owner may impersonate a member whose role is below theirs, never the owner or themselves."
    )]
    #[status(403)]
    CannotImpersonate {
        /// The organization's name.
        organization: String,
    },
    /// An impersonation is in progress already: `auth.leave_impersonation()` ends it.
    #[error("You're impersonating someone already. Stop that first.")]
    #[status(409)]
    AlreadyImpersonating,
    /// There's no impersonation to leave.
    #[error("Nobody is being impersonated in this session.")]
    #[status(409)]
    NotImpersonating,
    /// A route behind [`ProtectFromImpersonation`](crate::ProtectFromImpersonation), such as the
    /// member's password, while an admin is signed in as them.
    #[error(
        "This page is closed while you're signed in as someone else. Go back to your own account first."
    )]
    #[status(403)]
    ProtectedFromImpersonation,
    /// A slug given to an organization or project that isn't lowercase letters, digits and
    /// dashes.
    #[error(
        "\"{slug}\" can't be a slug: use lowercase letters, digits and dashes, as in acme-inc."
    )]
    #[status(422)]
    InvalidSlug {
        /// The slug.
        slug: String,
    },
    /// Not a domain name, such as a URL.
    #[error("\"{domain}\" isn't a domain name: give the host alone, as app.acme.com.")]
    #[status(422)]
    InvalidDomain {
        /// What was given.
        domain: String,
    },
    /// The organization hasn't added the domain, with `organization.domains().add(..)`.
    #[error("{organization} has no domain {domain}. Add it first.")]
    #[status(404)]
    DomainNotFound {
        /// The domain.
        domain: String,
        /// The organization's name.
        organization: String,
    },
    /// Another organization has the domain verified, until the daily
    /// `organization:verify-domains` finds its TXT record gone.
    #[error(
        "{domain} is verified for another organization. It frees up once that organization's TXT record is gone, at the next daily check."
    )]
    #[status(409)]
    DomainTaken {
        /// The domain.
        domain: String,
    },
    /// Joining by email domain needs the domain verified for the organization: publish the
    /// `txt_record()` of `organization.domains().add(..)`, then `verify()` it.
    #[error(
        "Verify {domain} before letting its addresses join: publish its TXT record at your DNS host, then verify it."
    )]
    #[status(409)]
    DomainNotVerified {
        /// The domain.
        domain: String,
    },
    /// Joining by email domain needs the user's address verified.
    #[error("Verify your email address first, then join.")]
    #[status(403)]
    EmailNotVerified,
    /// The organization doesn't take the user's email domain.
    #[error(
        "{organization} doesn't let addresses like yours join. Ask its owner or an admin for an invitation."
    )]
    #[status(403)]
    CannotJoin {
        /// The organization's name.
        organization: String,
    },
    /// Row-level security is for scoped models' tables.
    #[error(
        "No `#[belongs_to_organization]` or `#[belongs_to_project]` model has the table `{table}`, so row-level security has no tenant column to keep it to."
    )]
    NotScoped {
        /// The table.
        table: String,
    },
    /// `switch_to` or `current_organization` ran outside a route with a session.
    #[error(
        "The organization `switch_to` chooses is kept in the session, which only routes in the `web` group have. API clients send the `X-Organization` header instead."
    )]
    NoSession,
    /// A request behind [`ScopeSession`](crate::ScopeSession) whose session the first request
    /// through it bound to another organization, as a session cookie copied to another
    /// organization's host is.
    #[error("This session is for another organization. Sign out, then sign in here.")]
    #[status(403)]
    SessionOfAnotherOrganization,
}

impl Error {
    /// What the developer can do about a refusal, which its message, for the end user, leaves
    /// out.
    pub(crate) fn hint(&self) -> Option<String> {
        Some(match self {
            Self::CrossTenantWrite { .. } => {
                "Write it inside `without_organization_scope(..)` if you mean to.".to_owned()
            }
            Self::NoOrganizationNamed => "`ORGANIZATION_RESOLVERS` lists where `IdentifyOrganization` looks; on a route with a session, the user belongs to no organization.".to_owned(),
            Self::Unauthenticated => {
                "Put `Authenticate` before `IdentifyOrganization` on the route.".to_owned()
            }
            Self::SeatLimitReached { .. } => {
                "Raise it with `Plan::new(..).seats(..)` in your `PlanProvider`.".to_owned()
            }
            Self::PlanLimitReached { limit, .. } => {
                format!("Raise it with `Plan::new(..).max(\"{limit}\", ..)` in your `PlanProvider`.")
            }
            Self::OwnerCannotChange { .. } => {
                "Transfer ownership first with `organization.transfer_ownership(&new_owner)`."
                    .to_owned()
            }
            Self::OwnerIsTransferred => "Make someone the owner with `organization.transfer_ownership(&user)`, not with `Role::Owner`.".to_owned(),
            Self::OwnershipChanged { .. } => "This copy's `owner_id` is stale: load the organization again with `Organization::find_or_fail(id)`.".to_owned(),
            Self::NotInOrganization { .. } => {
                "Add the user with `organization.add_member(&user, role)` first.".to_owned()
            }
            Self::AlreadyImpersonating => "Leave it with `auth.leave_impersonation()` first, as `leave_impersonation::<User>` does.".to_owned(),
            Self::DomainNotFound { .. } => {
                "Add it with `organization.domains().add(..)`.".to_owned()
            }
            Self::DomainTaken { .. } => {
                "The daily `organization:verify-domains` checks the record again.".to_owned()
            }
            Self::DomainNotVerified { domain } => format!(
                "Publish the `txt_record()` of `organization.domains().add(\"{domain}\")`, then `verify()` it."
            ),
            Self::SessionOfAnotherOrganization => "`ScopeSession` binds a session to the organization of the first request through it. Leave the sign-out route, which calls `session.invalidate()`, out of `ScopeSession`, so a refused visitor can end the session and sign in here.".to_owned(),
            _ => return None,
        })
    }
}

/// The message, and the developer's hint, if the refusal has one.
impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = formatter.debug_struct("Error");
        debug.field("message", &format_args!("{self}"));
        if let Some(hint) = self.hint() {
            debug.field("hint", &format_args!("{hint}"));
        }
        debug.finish()
    }
}

fn missing_role(role: &str, level: &str) -> String {
    if role == "owner" {
        return format!("This page is for the owner of this {level}.");
    }
    format!(
        "This page needs the {role} role, or a higher one, in this {level}. Ask its owner or an admin to give you that role."
    )
}

fn missing_permission(permission: &str, level: &str, owner_only: bool) -> String {
    if owner_only {
        return format!(
            "This page needs the {permission} permission in this {level}, which only its owner has. Ask its owner."
        );
    }
    format!(
        "This page needs the {permission} permission in this {level}, which your role doesn't have. Ask its owner or an admin for a role that has it."
    )
}

fn plan_limit(plan: &str, limit: &str, allowed: u64) -> String {
    if allowed == 0 {
        return format!("The {plan} plan doesn't include {limit}. Upgrade the plan for them.");
    }
    format!(
        "The {plan} plan allows no more {limit}: its limit is {allowed}. Remove one, or upgrade the plan."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_tells_the_user_what_to_do_and_the_developer_in_debug() {
        let full = Error::PlanLimitReached {
            plan: "free".into(),
            limit: "projects".into(),
            allowed: 1,
        };
        assert_eq!(
            full.to_string(),
            "The free plan allows no more projects: its limit is 1. Remove one, or upgrade the plan."
        );
        assert!(
            format!("{full:?}")
                .contains("`Plan::new(..).max(\"projects\", ..)` in your `PlanProvider`"),
            "{full:?}"
        );

        let organization = || "Acme".to_owned();
        let domain = || "acme.com".to_owned();
        let refusals = [
            Error::CrossTenantWrite {
                model: "Invoice",
                level: "organization",
            },
            Error::OrganizationNotFound("acme".into()),
            Error::NoOrganizationNamed,
            Error::ProjectNotFound("website".into()),
            Error::Unauthenticated,
            Error::NotAMember,
            Error::MissingRole {
                role: "admin",
                level: "organization",
            },
            Error::MissingRole {
                role: "owner",
                level: "project",
            },
            Error::MissingPermission {
                permission: "billing:view",
                level: "organization",
                owner_only: true,
            },
            Error::MissingPermission {
                permission: "invoices:update",
                level: "project",
                owner_only: false,
            },
            Error::Suspended {
                organization: organization(),
            },
            Error::AlreadyAMember {
                organization: organization(),
            },
            Error::AlreadyInvited {
                email: "dana@example.com".into(),
                organization: organization(),
            },
            Error::SeatLimitReached {
                organization: organization(),
                seats: 3,
            },
            full.clone(),
            Error::PlanLimitReached {
                plan: "personal".into(),
                limit: "projects".into(),
                allowed: 0,
            },
            Error::InvitationExpired,
            Error::InvitationClosed("revoked"),
            Error::WrongRecipient {
                email: "dana@example.com".into(),
            },
            Error::LinkCannotBeDeclined,
            Error::InvitationNotFound,
            Error::CodeNotFound,
            Error::OwnerCannotChange {
                organization: organization(),
            },
            Error::OwnerIsTransferred,
            Error::OwnershipChanged {
                organization: organization(),
            },
            Error::NotInOrganization {
                organization: organization(),
            },
            Error::CannotImpersonate {
                organization: organization(),
            },
            Error::AlreadyImpersonating,
            Error::NotImpersonating,
            Error::ProtectedFromImpersonation,
            Error::InvalidSlug {
                slug: "Acme Inc".into(),
            },
            Error::InvalidDomain {
                domain: "https://acme.com".into(),
            },
            Error::DomainNotFound {
                domain: domain(),
                organization: organization(),
            },
            Error::DomainTaken { domain: domain() },
            Error::DomainNotVerified { domain: domain() },
            Error::EmailNotVerified,
            Error::CannotJoin {
                organization: organization(),
            },
            Error::SessionOfAnotherOrganization,
        ];
        // A code's mistake, which no member can fix, is a server error that tells the developer...
        let elsewhere = Error::NotInOrganizationDatabase { table: "members" };
        assert!(
            laravel::Error::from(elsewhere.clone())
                .status()
                .is_server_error()
        );
        assert!(
            elsewhere
                .to_string()
                .contains("Run the code inside `organization.execute(..)`, query `members` outside `central(..)`"),
            "{elsewhere}"
        );

        // A response shows these: no code in them, nor in any other a client gets...
        for refusal in refusals {
            let message = refusal.to_string();
            let status = laravel::Error::from(refusal).status();
            assert!(status.is_client_error(), "{message}: {status}");
            assert!(
                !message.contains(['`', '(']) && !message.contains("::"),
                "{message}"
            );
        }
    }
}
