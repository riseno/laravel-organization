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
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status)]
#[non_exhaustive]
pub enum Error {
    /// Code that needs the current organization ran without one.
    #[error(
        "No organization is current. Put `IdentifyOrganization` on the route, or run the code inside `organization.execute(..)`; read every organization's rows with `without_organization_scope()`."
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
    #[error(
        "This `{model}` belongs to another {level}. Write it inside `without_organization_scope(..)` if you mean to."
    )]
    #[status(403)]
    CrossTenantWrite {
        /// The model, such as `Invoice`.
        model: &'static str,
        /// `organization` or `project`.
        level: &'static str,
    },
    /// The request names an organization that isn't there, or doesn't name one at all.
    #[error("No organization matches `{0}`.")]
    #[status(404)]
    OrganizationNotFound(String),
    /// No resolver found an organization's name in the request.
    #[error(
        "This request doesn't name an organization. Name it in the path, the subdomain or the `X-Organization` header, or switch to one first."
    )]
    #[status(404)]
    NoOrganizationNamed,
    /// Projects are turned off, with `ORGANIZATION_PROJECTS=false`.
    #[error(
        "Projects are turned off: set `ORGANIZATION_PROJECTS=true` to give organizations projects."
    )]
    ProjectsTurnedOff,
    /// The request names a project that isn't in the current organization.
    #[error("No project in this organization matches `{0}`.")]
    #[status(404)]
    ProjectNotFound(String),
    /// A guest asked for an organization's page.
    #[error("Sign in first: put `Authenticate` before `IdentifyOrganization` on the route.")]
    #[status(401)]
    Unauthenticated,
    /// The user isn't a member of the organization. It doesn't name the organization, which
    /// someone who tries its slug shouldn't learn.
    #[error(
        "You aren't a member of this organization. Ask one of its admins to invite you, or switch to one of your own."
    )]
    #[status(403)]
    NotAMember,
    /// A route behind [`RequireRole`](crate::RequireRole) for a member whose role is below it.
    #[error(
        "This page needs the `{role}` role, or a higher one, in this {level}. Ask one of its admins to give you that role."
    )]
    #[status(403)]
    MissingRole {
        /// The role the route asks for.
        role: &'static str,
        /// `organization` or `project`.
        level: &'static str,
    },
    /// A route behind [`RequirePermission`](crate::RequirePermission) for a member whose role
    /// doesn't have the permission.
    #[error(
        "This page needs the `{permission}` permission in this {level}, which your role doesn't have. Ask one of its admins for a role that has it."
    )]
    #[status(403)]
    MissingPermission {
        /// The permission the route asks for, such as `invoices:update`.
        permission: &'static str,
        /// `organization` or `project`.
        level: &'static str,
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
    /// The organization's plan has no seat left.
    #[error(
        "{organization} has used all {seats} of its seats. Remove a member or revoke an invitation, or raise the plan's limit."
    )]
    #[status(403)]
    SeatLimitReached {
        /// The organization's name.
        organization: String,
        /// How many members the plan allows.
        seats: u64,
    },
    /// The organization's plan allows no more of a limit, such as `projects`.
    #[error(
        "The {plan} plan allows {allowed} {limit}. Remove one, or move the organization to a plan with a higher `{limit}` limit: `Plan::new(..).max(\"{limit}\", ..)` in your `PlanProvider`."
    )]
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
    /// The organization's owner can't be removed, demoted or overridden.
    #[error(
        "The owner of {organization} can't lose that role. Transfer ownership first with `organization.transfer_ownership(&new_owner)`."
    )]
    #[status(409)]
    OwnerCannotChange {
        /// The organization's name.
        organization: String,
    },
    /// Ownership moves with `transfer_ownership`, not with a role.
    #[error(
        "Make someone the owner with `organization.transfer_ownership(&user)`, not with `Role::Owner`."
    )]
    #[status(422)]
    OwnerIsTransferred,
    /// A project's role needs the user in the organization first.
    #[error("Add the user to {organization} first, with `organization.add_member(&user, role)`.")]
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
    /// An impersonation is in progress already.
    #[error(
        "You're impersonating someone already. Leave that first with `auth.leave_impersonation()`."
    )]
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
    #[error("`{slug}` can't be a slug: use lowercase letters, digits and dashes, as `acme-inc`.")]
    #[status(422)]
    InvalidSlug {
        /// The slug.
        slug: String,
    },
    /// Not a domain name, such as a URL.
    #[error("`{domain}` isn't a domain name: give the host alone, as `app.acme.com`.")]
    #[status(422)]
    InvalidDomain {
        /// What was given.
        domain: String,
    },
    /// The organization hasn't added the domain.
    #[error(
        "{organization} has no domain `{domain}`. Add it with `organization.domains().add(..)`."
    )]
    #[status(404)]
    DomainNotFound {
        /// The domain.
        domain: String,
        /// The organization's name.
        organization: String,
    },
    /// Another organization has the domain verified.
    #[error(
        "`{domain}` is verified for another organization. It frees up once that one's TXT record is gone, at the next `organization:verify-domains`."
    )]
    #[status(409)]
    DomainTaken {
        /// The domain.
        domain: String,
    },
    /// Joining by email domain needs the domain verified for the organization.
    #[error(
        "Verify `{domain}` before letting its addresses join: publish its TXT record, from `organization.domains().add(\"{domain}\")`, then `verify()` it."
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
        "{organization} doesn't let addresses like yours join. Ask one of its admins for an invitation."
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
    /// `switch_to` ran outside a route with a session.
    #[error(
        "`switch_to` keeps the organization in the session, which only routes in the `web` group have. API clients send the `X-Organization` header instead."
    )]
    NoSession,
}
